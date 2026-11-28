import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { fetchMe, renameMe } from "./api";
import { PanelError, Skeleton } from "./ui";

function RenameForm({ current }: { current: string }) {
  const qc = useQueryClient();
  const [name, setName] = useState(current);
  const save = useMutation({
    mutationFn: () => renameMe(name),
    onSuccess: (r) => {
      setName(r.display_name);
      qc.invalidateQueries();
    },
  });
  return (
    <form className="panel" onSubmit={(e) => { e.preventDefault(); save.mutate(); }}>
      <input aria-label="Your name" maxLength={30} autoComplete="off" value={name} onChange={(e) => { setName(e.target.value); save.reset(); }} />
      {save.error && <PanelError error={save.error} />}
      {save.isSuccess && <p role="status">Saved.</p>}
      <div className="actions">
        <button className="primary" disabled={save.isPending || !name.trim()}>Save</button>
      </div>
    </form>
  );
}

/** Where a known player changes the name shown beside their picks, past seasons included. */
export function Rename() {
  const { data: me, error } = useQuery({ queryKey: ["me"], queryFn: fetchMe });
  if (error) return <PanelError error={error} />;
  if (!me) return <Skeleton lines={2} />;
  if (!me.signed_in || !me.known) return <p role="status">Only players can change their name. <a href="/signin">Sign in</a> with your player email.</p>;
  return (
    <div className="picks suggest narrow">
      <h2 className="label">Change name</h2>
      <RenameForm current={me.display_name} />
    </div>
  );
}
