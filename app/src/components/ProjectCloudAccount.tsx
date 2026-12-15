// Which cloud account a project's agents work in, picked from the ones its owner may use. The org
// sets accounts up in the console (Connections); a project uses one or none.
import React, { useState } from "react";
import { api, ApiError, ProjectCloudAccount } from "../api";
import { cloudAccountLost } from "../screens/settings/states";
import { errText } from "../util";
import { FormError, Select } from "../ui";

const PROVIDER: Record<string, string> = { aws: "AWS", gcp: "Google Cloud", azure: "Azure" };

/** "AWS · Acme dev (…4821)": the name with enough of the account id to tell two apart. */
export function cloudChoiceLabel(a: { name: string; account: string; provider: string }): string {
  return `${PROVIDER[a.provider] ?? a.provider} · ${a.name} (…${a.account.slice(-4)})`;
}

export function ProjectCloudAccountPicker({ pid, cloud, onChange }: { pid: string; cloud: ProjectCloudAccount; onChange: (c: ProjectCloudAccount) => void }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const lost = cloudAccountLost(cloud);
  const known = cloud.accounts.some((a) => a.id === cloud.account);
  const pick = async (id: string) => {
    if (busy || id === (cloud.account ?? "")) return;
    setBusy(true); setErr(null);
    try { onChange(await api.setProjectCloudAccount(pid, id || null)); }
    catch (e) {
      setErr(e instanceof ApiError && e.code === "not_allowed" ? "This project's owner may not use that account. An org admin decides who may, on Connections in the console." : errText(e));
    } finally { setBusy(false); }
  };
  return (
    <div className="flex min-w-0 max-w-full flex-col items-end gap-1.5">
      <Select value={cloud.account ?? ""} onValueChange={(v) => void pick(v)} disabled={busy} invalid={lost} aria-label="Cloud account" className="w-[280px] max-w-full" testid="cloud-account-pick">
        <option value="">None</option>
        {cloud.account && !known && <option value={cloud.account} disabled>An account that is no longer available</option>}
        {cloud.accounts.map((a) => <option key={a.id} value={a.id}>{cloudChoiceLabel(a)}</option>)}
      </Select>
      {lost && !err && <FormError>Agents can't reach this account any more. Pick another, or None.</FormError>}
      {err && <FormError>{err}</FormError>}
    </div>
  );
}
