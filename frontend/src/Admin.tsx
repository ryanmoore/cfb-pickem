import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { applyDraft, deleteDraft, dryRunDraft, fetchAllRequests, fetchBackup, fetchMe, fetchFeed, fetchGames, fetchPickDeadlines, fetchProgress, ingestRequest, publishDraft, clearResult, recordResult, removePickDeadline, setPickDeadline, type AdminResult, type FeatureRequest, type FeedGameState, type LoadSummary, type Season } from "./api";
import { documentYear, localInput } from "./admin";
import { Cells } from "./picks/Cells";
import { toGames } from "./picks/model";
import { requestDate } from "./Suggest";
import { formatKickoff } from "./picks/kickoff";
import { Tabs, showTab, tabInUrl } from "./Tabs";
import { PanelError, Skeleton, useSeasons } from "./ui";
import "./admin.css";

type Failure = Exclude<AdminResult<never>, { kind: "ok" }>;
type View = { kind: "dry" | "applied"; summary: LoadSummary } | Failure;

function Failed({ result }: { result: Failure }) {
  if (result.kind === "problems") {
    return (
      <div role="alert" className="error">
        <b>{result.problems.length} problem{result.problems.length === 1 ? "" : "s"} in the document</b>
        <ul className="problems">
          {result.problems.map((p, i) => <li key={i}>{p}</li>)}
        </ul>
      </div>
    );
  }
  return (
    <p role="alert" className="error">
      {result.kind === "signedout" ? (
        <>The server couldn't be reached, or your sign-in has lapsed. <a href="/signin">Sign in again</a> and retry.</>
      ) : (
        result.message
      )}
    </p>
  );
}

const names = (m: Record<string, string>) => Object.values(m).join(", ") || "none";

function Summary({ s }: { s: LoadSummary }) {
  return (
    <dl className="summary">
      <dt>Season</dt><dd>{s.year}{s.replaces_draft && " (replaces the current draft)"}</dd>
      <dt>Games</dt><dd>{s.games}, of which {s.playoff_games} playoff</dd>
      <dt>Teams</dt><dd>{s.teams}</dd>
      <dt>Locks</dt><dd>{formatKickoff(s.locks_at)}</dd>
      <dt>New bowls</dt><dd>{names(s.new_bowls)}</dd>
      <dt>New teams</dt><dd>{names(s.new_teams)}</dd>
    </dl>
  );
}

function DocumentPanel() {
  const qc = useQueryClient();
  const [text, setText] = useState("");
  const [view, setView] = useState<View | null>(null);
  const [busy, setBusy] = useState(false);

  const run = async (apply: boolean) => {
    const year = documentYear(text);
    if (typeof year === "string") return setView({ kind: "failed", message: year });
    setBusy(true);
    const r = await (apply ? applyDraft : dryRunDraft)(year, text);
    setBusy(false);
    if (r.kind !== "ok") return setView(r);
    setView({ kind: apply ? "applied" : "dry", summary: r.body.summary });
    if (apply) qc.invalidateQueries({ queryKey: ["seasons"] });
  };

  return (
    <section className="panel">
      <h2>Season document</h2>
      <label className="file">
        Choose a .json file
        <input type="file" accept=".json,application/json" onChange={async (e) => {
          const file = e.target.files?.[0];
          if (file) { setText(await file.text()); setView(null); }
        }} />
      </label>
      <textarea
        aria-label="Season document"
        placeholder="Or paste the document here"
        spellCheck={false}
        value={text}
        onChange={(e) => { setText(e.target.value); setView(null); }}
      />
      <div className="actions">
        <button disabled={busy || !text.trim()} onClick={() => run(false)}>Dry run</button>
        <button className="primary" disabled={busy || view?.kind !== "dry"} onClick={() => run(true)}>Apply as draft</button>
      </div>
      {busy && <Skeleton />}
      {view && ("summary" in view ? (
        <div role="status">
          <p className="ok">
            {view.kind === "dry" ? "Valid. Applying would create:" : <>Applied as a draft. <a href={`/?season=${view.summary.year}`}>Preview {view.summary.year}</a></>}
          </p>
          <Summary s={view.summary} />
        </div>
      ) : (
        <Failed result={view} />
      ))}
    </section>
  );
}

function DraftRow({ season }: { season: Season }) {
  const qc = useQueryClient();
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Failure | null>(null);
  const act = async (call: typeof publishDraft, ask: string) => {
    if (!confirm(ask)) return;
    setBusy(true);
    const r = await call(season.year);
    setBusy(false);
    if (r.kind === "ok") qc.invalidateQueries({ queryKey: ["seasons"] });
    else setFailure(r);
  };
  return (
    <li>
      <div className="draft">
        <b>{season.year}</b>
        <a href={`/?season=${season.year}`}>Preview</a>
        <button className="primary" disabled={busy} onClick={() => act(publishDraft, `Publish ${season.year}? Everyone will see it.`)}>Publish</button>
        <button disabled={busy} onClick={() => act(deleteDraft, `Delete the ${season.year} draft and any picks saved on it?`)}>Delete draft</button>
      </div>
      {failure && <Failed result={failure} />}
    </li>
  );
}

function Drafts() {
  const { data: seasons, error } = useSeasons();
  const drafts = seasons?.filter((s) => s.draft);
  return (
    <section className="panel">
      <h2>Drafts</h2>
      {error ? <PanelError error={error} /> : !drafts ? <Skeleton lines={2} /> : drafts.length ? (
        <ul className="drafts">{drafts.map((s) => <DraftRow key={s.year} season={s} />)}</ul>
      ) : (
        <p>No drafts.</p>
      )}
    </section>
  );
}

const DAY = 24 * 60 * 60 * 1000;

/** Players with extra time to pick in a locked season; each sees that season as still open until their deadline. */
function Deadlines() {
  const qc = useQueryClient();
  const { data: seasons, error: seasonsError } = useSeasons();
  const [chosen, setChosen] = useState<number | null>(null);
  const [user, setUser] = useState("");
  const [until, setUntil] = useState(() => localInput(new Date(Date.now() + DAY)));
  const [failure, setFailure] = useState<Error | null>(null);
  const published = seasons?.filter((s) => !s.draft);
  const year = chosen ?? published?.[0]?.year;
  const deadlines = useQuery({ queryKey: ["admin-deadlines", year], queryFn: () => fetchPickDeadlines(year!), enabled: year !== undefined });
  const players = useQuery({ queryKey: ["progress", year], queryFn: () => fetchProgress(year!), enabled: year !== undefined });
  const name = (id: number) => players.data?.find((p) => p.id === id)?.display_name ?? `Player ${id}`;
  const change = (call: Promise<unknown>) =>
    call.then(() => { setFailure(null); return qc.invalidateQueries({ queryKey: ["admin-deadlines", year] }); }, setFailure);
  const error = seasonsError ?? deadlines.error ?? players.error;
  return (
    <section className="panel">
      <h2>Late deadlines</h2>
      {error ? <PanelError error={error} /> : !published || !deadlines.data || !players.data ? <Skeleton lines={3} /> : (
        <>
          <label className="seasonpick">
            Season
            <select value={year} onChange={(e) => setChosen(Number(e.target.value))}>
              {published.map((s) => <option key={s.year} value={s.year}>{s.year}</option>)}
            </select>
          </label>
          <ul className="deadlines">
            {deadlines.data.map((d) => (
              <li key={d.user_id}>
                <b>{name(d.user_id)}</b> {formatKickoff(d.deadline_at)}
                <button onClick={() => change(removePickDeadline(year!, d.user_id))}>Remove</button>
              </li>
            ))}
            {!deadlines.data.length && <li>None.</li>}
          </ul>
          <div className="actions">
            <select aria-label="Player" value={user} onChange={(e) => setUser(e.target.value)}>
              <option value="">Player…</option>
              {players.data.map((p) => <option key={p.id} value={p.id}>{p.display_name}</option>)}
            </select>
            <input type="datetime-local" aria-label="Deadline" value={until} onChange={(e) => setUntil(e.target.value)} />
            <button className="primary" disabled={!user || !until} onClick={() => change(setPickDeadline(year!, Number(user), new Date(until).toISOString()))}>Set deadline</button>
          </div>
          {failure && <PanelError error={failure} />}
        </>
      )}
    </section>
  );
}

const FLAGS = {
  unmapped: "Feed: its finished game has other teams",
  disagrees: "Feed: it names the other winner; the recorded result stands",
  ambiguous: "Feed: no single match for its id; set it by hand",
};

/** What the results feed has done about a game: a flag first, then a missing id, then where its polling stands. */
function feedNote(f: FeedGameState | undefined, decided: boolean) {
  if (!f) return null;
  const text = f.flag ? FLAGS[f.flag] : !f.has_id ? "no feed id" : decided ? null : f.next_poll_at ? "waiting for the feed" : "the feed gave up";
  return text && <small className={"feednote" + (f.flag ? " flag" : "")}>{text}</small>;
}

/** Record or clear each game's winner; games that have kicked off without a result come first. A tap only stages a change, which Save applies. */
function Results() {
  const qc = useQueryClient();
  const { data: seasons, error: seasonsError } = useSeasons();
  const [chosen, setChosen] = useState<number | null>(null);
  const [failure, setFailure] = useState<Error | null>(null);
  const [pending, setPending] = useState<{ game: number; slot?: number } | null>(null);
  const [busy, setBusy] = useState(false);
  const published = seasons?.filter((s) => !s.draft);
  const year = chosen ?? published?.[0]?.year;
  const api = useQuery({ queryKey: ["games", year], queryFn: () => fetchGames(year!), enabled: year !== undefined });
  // A failed feed read only drops the notes; the games still list.
  const feed = useQuery({ queryKey: ["admin-feed", year], queryFn: () => fetchFeed(year!), enabled: year !== undefined });
  const feedOf = new Map(feed.data?.games.map((f) => [f.game_id, f]));
  const save = async () => {
    if (!pending) return;
    setBusy(true);
    try {
      await (pending.slot === undefined ? clearResult(year!, pending.game) : recordResult(year!, pending.game, pending.slot));
      setFailure(null);
      setPending(null);
      await Promise.all(["games", "standings", "picks"].map((k) => qc.invalidateQueries({ queryKey: [k] })));
    } catch (e) {
      setFailure(e as Error);
    } finally {
      setBusy(false);
    }
  };
  const now = new Date().toISOString();
  const due = (g: { kickoffAt: string; winner?: number }) => g.winner === undefined && g.kickoffAt <= now;
  const games = api.data && toGames(api.data.games).sort((a, b) => Number(due(b)) - Number(due(a)) || a.kickoffAt.localeCompare(b.kickoffAt));
  const error = seasonsError ?? api.error;
  const cancel = <button disabled={busy} onClick={() => setPending(null)}>{pending?.slot === undefined ? "Keep" : "Cancel"}</button>;
  return (
    <section className="panel">
      <h2>Results</h2>
      {error ? <PanelError error={error} /> : !published || !games ? <Skeleton lines={3} /> : (
        <>
          <label className="seasonpick">
            Season
            <select value={year} onChange={(e) => { setChosen(Number(e.target.value)); setPending(null); }}>
              {published.map((s) => <option key={s.year} value={s.year}>{s.year}</option>)}
            </select>
          </label>
          {failure && <PanelError error={failure} />}
          {feed.data && (
            <p className="feedline">
              Feed calls this month: {feed.data.calls} of {feed.data.limit}. Feed ids: {feed.data.games.filter((f) => f.has_id).length} of {feed.data.games.length} games.
            </p>
          )}
          <ul className="results">
            {games.map((g) => {
              const mine = pending?.game === g.id ? pending : null;
              const staged = mine?.slot !== undefined;
              return (
                <li key={g.id} className={(due(g) ? "due" : "") + (staged ? " staged" : "")}>
                  <Cells
                    game={staged ? { ...g, winner: undefined } : g}
                    pts={0}
                    pick={staged ? mine.slot : g.winner}
                    lite={staged}
                    onPick={g.slots.every((s) => s.look) ? (slot) => setPending({ game: g.id, slot }) : undefined}
                    end={staged && (
                      <span className="confirm">
                        <button className="primary" disabled={busy} onClick={save}>Save</button>
                        {cancel}
                      </span>
                    )}
                  />
                  {feedNote(feedOf.get(g.id), g.winner !== undefined)}
                  {g.winner !== undefined && !staged && (mine ? (
                    <span className="confirm clear">
                      Clear this result?
                      <button className="danger" disabled={busy} onClick={save}>Clear result</button>
                      {cancel}
                    </span>
                  ) : (
                    <button className="quiet" onClick={() => setPending({ game: g.id })}>Clear result…</button>
                  ))}
                </li>
              );
            })}
          </ul>
        </>
      )}
    </section>
  );
}

function RequestRow({ request }: { request: FeatureRequest }) {
  const qc = useQueryClient();
  const [error, setError] = useState<Error | null>(null);
  const ingest = () => ingestRequest(request.id).then(() => qc.invalidateQueries({ queryKey: ["admin-requests"] }), setError);
  return (
    <li>
      <p>{request.body}</p>
      <small>
        {request.display_name}, {requestDate(request.created_at)}
        {request.ingested_at ? <b className="seen">Ingested</b> : <button onClick={ingest}>Mark ingested</button>}
      </small>
      {error && <PanelError error={error} />}
    </li>
  );
}

function Requests() {
  const { data, error } = useQuery({ queryKey: ["admin-requests"], queryFn: fetchAllRequests });
  return (
    <section className="panel">
      <h2>Requests</h2>
      {error ? <PanelError error={error} /> : !data ? <Skeleton lines={2} /> : data.length ? (
        <ul className="requests">{data.map((r) => <RequestRow key={r.id} request={r} />)}</ul>
      ) : (
        <p>No requests.</p>
      )}
    </section>
  );
}

/** One line on the nightly backup; a failed read drops only the line. */
function BackupLine() {
  const { data } = useQuery({ queryKey: ["admin-backup"], queryFn: fetchBackup });
  if (data === undefined) return null;
  const when = (t: string | null) => (t ? new Date(t).toLocaleString() : "never");
  return (
    <p className="feedline">
      Last backup: {when(data?.last_success ?? null)}.{data?.last_error && ` The latest attempt failed: ${data.last_error}`}
    </p>
  );
}

const TABS = ["results", "deadlines", "seasons", "requests"] as const;
const LABELS = { results: "Results", deadlines: "Deadlines", seasons: "Seasons", requests: "Requests" };

/** Loads a season from a document, previews the draft and publishes it; admins only. */
export function Admin() {
  const { data: me, error } = useQuery({ queryKey: ["me"], queryFn: fetchMe });
  const [tab, setTab] = useState(() => tabInUrl(TABS));
  if (error) return <PanelError error={error} />;
  if (!me) return <Skeleton lines={4} />;
  if (!me.signed_in || !me.known || !me.is_admin) return <p role="status">This page is for admins only.</p>;
  return (
    <div className="picks admin narrow">
      <h2 className="label">Admin</h2>
      <BackupLine />
      <Tabs tabs={TABS} name="Admin" tab={tab} labels={LABELS} onChoose={(t) => { showTab(t, TABS); setTab(t); }} />
      {tab === "results" && <Results />}
      {tab === "deadlines" && <Deadlines />}
      {tab === "seasons" && <><DocumentPanel /><Drafts /></>}
      {tab === "requests" && <Requests />}
    </div>
  );
}
