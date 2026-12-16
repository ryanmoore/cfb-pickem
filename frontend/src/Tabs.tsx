export const PICK_TABS = ["bowls", "playoff"] as const;
export type PickTab = (typeof PICK_TABS)[number];

/** `?tab=` names a tab; anything unknown gives the first, which has no `?tab=` of its own. */
export const tabInUrl = <T extends string>(tabs: readonly T[]): T => tabs.find((t) => t === new URLSearchParams(location.search).get("tab")) ?? tabs[0];

/** Records the tab in the URL and scrolls to the top. */
export function showTab<T extends string>(t: T, tabs: readonly T[]) {
  const q = new URLSearchParams(location.search);
  if (t === tabs[0]) q.delete("tab");
  else q.set("tab", t);
  history.replaceState(null, "", `?${q}`);
  scrollTo(0, 0);
}

export function Tabs<T extends string>({ tabs, tab, labels, name, onChoose }: { tabs: readonly T[]; tab: T; labels: Record<T, string>; name: string; onChoose: (t: T) => void }) {
  return (
    <div className="tabs" role="tablist" aria-label={name}>
      {tabs.map((t) => (
        <button key={t} role="tab" aria-selected={tab === t} className={tab === t ? "on" : ""} onClick={() => onChoose(t)}>
          {labels[t]}
        </button>
      ))}
    </div>
  );
}
