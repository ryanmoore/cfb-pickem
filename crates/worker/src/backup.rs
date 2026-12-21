//! Nightly D1 -> S3 backup.
//!
//! D1 exports through Cloudflare's REST API: start a polling export, re-POST
//! with the returned bookmark until it completes, then download the SQL from
//! the signed URL and PUT it to S3. The export auto-cancels if it is not
//! polled continuously.

use jiff::Timestamp;
use pickem_core::backup::{excerpt, step, truncate, Step, POLL_INTERVAL};
use pickem_core::sigv4::{sign_put, PutObject};
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen::JsValue;
use worker::{Delay, Env, Error, Fetch, Headers, Method, Request, RequestInit, Result};

#[derive(Deserialize)]
struct Envelope {
    success: bool,
    #[serde(default)]
    errors: Value,
    result: Option<Value>,
}

fn var(env: &Env, name: &str) -> Result<String> {
    env.var(name).map(|v| v.to_string())
}

/// One answer from the export API: the export object it carries.
async fn poll(url: &str, token: &str, bookmark: Option<&str>) -> Result<Value> {
    let mut body = json!({ "output_format": "polling" });
    if let Some(b) = bookmark {
        body["current_bookmark"] = json!(b);
    }
    let headers = Headers::new();
    headers.set("Authorization", &format!("Bearer {token}"))?;
    headers.set("Content-Type", "application/json")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(&body.to_string())));
    let mut resp = Fetch::Request(Request::new_with_init(url, &init)?).send().await?;
    let status = resp.status_code();
    let text = resp.text().await?;
    let envelope: Envelope = serde_json::from_str(&text)
        .map_err(|_| Error::RustError(format!("export API answered {status}: {}", truncate(&text))))?;
    match envelope.result {
        Some(export) if envelope.success => Ok(export),
        _ => Err(Error::RustError(format!("export API answered {status}: {}", excerpt(&envelope.errors)))),
    }
}

async fn export_signed_url(env: &Env) -> Result<String> {
    let url = format!(
        "https://api.cloudflare.com/client/v4/accounts/{}/d1/database/{}/export",
        var(env, "CF_ACCOUNT_ID")?,
        var(env, "D1_DATABASE_ID")?
    );
    let token = env.secret("D1_EXPORT_TOKEN")?.to_string();
    let mut bookmark: Option<String> = None;
    for polls_made in 1.. {
        let export = poll(&url, &token, bookmark.as_deref()).await?;
        match step(polls_made, &export) {
            Step::Complete => {
                return export["result"]["signed_url"]
                    .as_str()
                    .map(String::from)
                    .ok_or_else(|| Error::RustError("export complete without a signed_url".into()))
            }
            Step::Fail(reason) => return Err(Error::RustError(reason)),
            Step::Wait => {
                let next = |key| export[key].as_str().map(String::from);
                bookmark = next("current_bookmark").or(next("at_bookmark")).or(bookmark);
            }
        }
        Delay::from(POLL_INTERVAL).await;
    }
    unreachable!("step fails once the poll budget is spent")
}

pub async fn run(env: &Env, now: Timestamp) -> Result<()> {
    let dump_url = export_signed_url(env).await?;
    let mut download = Fetch::Url(dump_url.parse().map_err(|_| Error::RustError("bad signed_url".into()))?).send().await?;
    if download.status_code() != 200 {
        return Err(Error::RustError(format!("dump download answered {}", download.status_code())));
    }
    let dump = download.bytes().await?;
    if dump.is_empty() {
        return Err(Error::RustError("dump download was empty".into()));
    }

    let prefix = var(env, "S3_PREFIX")?;
    let key = format!("{}/pickem-{}.sql", prefix.trim_matches('/'), now.strftime("%Y-%m-%d"));
    let signed = sign_put(&PutObject {
        access_key_id: &env.secret("AWS_ACCESS_KEY_ID")?.to_string(),
        secret_access_key: &env.secret("AWS_SECRET_ACCESS_KEY")?.to_string(),
        region: &var(env, "S3_REGION")?,
        bucket: &var(env, "S3_BUCKET")?,
        key: &key,
        now,
    });
    let headers = Headers::new();
    for (name, value) in &signed.headers {
        headers.set(name, value)?;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Put)
        .with_headers(headers)
        .with_body(Some(js_sys::Uint8Array::from(dump.as_slice()).into()));
    let mut resp = Fetch::Request(Request::new_with_init(&signed.url, &init)?).send().await?;
    if resp.status_code() != 200 {
        return Err(Error::RustError(format!(
            "S3 PUT answered {}: {}",
            resp.status_code(),
            truncate(&resp.text().await.unwrap_or_default())
        )));
    }
    Ok(())
}
