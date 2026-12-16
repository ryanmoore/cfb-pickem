//! The results feed over the Worker's `fetch`.

use pickem_core::cfbd::{games_url, parse_games};
use pickem_core::results_feed::{FeedGame, ResultsFeed};
use worker::{Fetch, Headers, Request, RequestInit};

pub struct HttpFeed {
    pub base: String,
    pub key: String,
}

impl ResultsFeed for HttpFeed {
    async fn games(&self, year: u16) -> Result<Vec<FeedGame>, String> {
        let headers = Headers::new();
        headers.set("Authorization", &format!("Bearer {}", self.key)).map_err(|e| e.to_string())?;
        headers.set("Accept", "application/json").map_err(|e| e.to_string())?;
        let mut init = RequestInit::new();
        init.with_headers(headers);
        let request = Request::new_with_init(&games_url(&self.base, year), &init).map_err(|e| e.to_string())?;
        let mut response = Fetch::Request(request).send().await.map_err(|e| e.to_string())?;
        if response.status_code() != 200 {
            return Err(format!("results feed answered {}", response.status_code()));
        }
        parse_games(&response.text().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }
}
