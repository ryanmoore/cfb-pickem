import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { fetchMe, fetchMyRequests, submitRequest, type FeatureRequest } from "./api";
import { PanelError, Skeleton } from "./ui";

const MAX_CHARS = 2000;

export const requestDate = (iso: string) => new Date(iso).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });

function SuggestForm() {
  const qc = useQueryClient();
  const [text, setText] = useState("");
  const [error, setError] = useState<Error | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = async () => {
    setBusy(true);
    try {
      await submitRequest(text);
      setText("");
      setError(null);
      qc.invalidateQueries({ queryKey: ["requests"] });
    } catch (e) {
      setError(e as Error);
    }
    setBusy(false);
  };
  return (
    <section className="panel">
      <textarea
        aria-label="Your suggestion"
        placeholder="What would make the pool better?"
        maxLength={MAX_CHARS}
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
      {error && <PanelError error={error} />}
      <div className="actions">
        <button className="primary" disabled={busy || !text.trim()} onClick={submit}>Submit</button>
      </div>
    </section>
  );
}

function MyRequests() {
  const { data, error } = useQuery({ queryKey: ["requests"], queryFn: fetchMyRequests });
  return (
    <section className="panel">
      <h2>Your suggestions</h2>
      {error ? <PanelError error={error} /> : !data ? <Skeleton lines={2} /> : data.length ? (
        <ul className="requests">{data.map((r: FeatureRequest) => (
          <li key={r.id}>
            <p>{r.body}</p>
            <small>{requestDate(r.created_at)}{r.ingested_at && <b className="seen">Seen</b>}</small>
          </li>
        ))}</ul>
      ) : (
        <p>Nothing yet.</p>
      )}
    </section>
  );
}

/** Where a known player sends feature ideas and sees what they have sent. */
export function Suggest() {
  const { data: me, error } = useQuery({ queryKey: ["me"], queryFn: fetchMe });
  if (error) return <PanelError error={error} />;
  if (!me) return <Skeleton lines={4} />;
  if (!me.signed_in || !me.known) return <p role="status">Only players can send suggestions. <a href="/signin">Sign in</a> with your player email.</p>;
  return (
    <div className="picks suggest narrow">
      <h2 className="label">Suggest a feature</h2>
      <SuggestForm />
      <MyRequests />
    </div>
  );
}
