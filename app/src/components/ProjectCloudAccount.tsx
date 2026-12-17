// Which cloud account a project's agents work in, picked from the ones its owner may use. The org
// sets accounts up in the console (Connections); a project uses one or none.
import React, { useState } from "react";
import { api, ApiError, ProjectCloudAccount } from "../api";
import { cloudAccountLost } from "../screens/settings/states";
import { errText } from "../util";
import { FormError, Select } from "../ui";

const PROVIDER: Record<string, string> = { aws: "AWS", gcp: "Google Cloud", azure: "Azure" };

/** AWS's commercial regions, for a project's agents' default region. */
export const AWS_REGIONS: [code: string, name: string][] = [
  ["us-east-1", "US East (N. Virginia)"], ["us-east-2", "US East (Ohio)"], ["us-west-1", "US West (N. California)"],
  ["us-west-2", "US West (Oregon)"], ["ca-central-1", "Canada (Central)"], ["ca-west-1", "Canada West (Calgary)"],
  ["mx-central-1", "Mexico (Central)"], ["sa-east-1", "South America (São Paulo)"],
  ["eu-central-1", "Europe (Frankfurt)"], ["eu-central-2", "Europe (Zurich)"], ["eu-west-1", "Europe (Ireland)"],
  ["eu-west-2", "Europe (London)"], ["eu-west-3", "Europe (Paris)"], ["eu-north-1", "Europe (Stockholm)"],
  ["eu-south-1", "Europe (Milan)"], ["eu-south-2", "Europe (Spain)"],
  ["ap-east-1", "Asia Pacific (Hong Kong)"], ["ap-south-1", "Asia Pacific (Mumbai)"], ["ap-south-2", "Asia Pacific (Hyderabad)"],
  ["ap-northeast-1", "Asia Pacific (Tokyo)"], ["ap-northeast-2", "Asia Pacific (Seoul)"], ["ap-northeast-3", "Asia Pacific (Osaka)"],
  ["ap-southeast-1", "Asia Pacific (Singapore)"], ["ap-southeast-2", "Asia Pacific (Sydney)"], ["ap-southeast-3", "Asia Pacific (Jakarta)"],
  ["ap-southeast-4", "Asia Pacific (Melbourne)"], ["ap-southeast-5", "Asia Pacific (Malaysia)"], ["ap-southeast-7", "Asia Pacific (Thailand)"],
  ["me-central-1", "Middle East (UAE)"], ["me-south-1", "Middle East (Bahrain)"], ["il-central-1", "Israel (Tel Aviv)"],
  ["af-south-1", "Africa (Cape Town)"],
];

/** "us-west-2 · US West (Oregon)", or the code alone for one not in the list. */
export function regionLabel(code: string): string {
  const name = AWS_REGIONS.find(([c]) => c === code)?.[1];
  return name ? `${code} · ${name}` : code;
}

/** "AWS · Acme dev (…4821)": the name with enough of the account id to tell two apart. */
export function cloudChoiceLabel(a: { name: string; account: string; provider: string }): string {
  return `${PROVIDER[a.provider] ?? a.provider} · ${a.name} (…${a.account.slice(-4)})`;
}

export function ProjectCloudAccountPicker({ pid, cloud, onChange }: { pid: string; cloud: ProjectCloudAccount; onChange: (c: ProjectCloudAccount) => void }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const lost = cloudAccountLost(cloud);
  const known = cloud.accounts.some((a) => a.id === cloud.account);
  const chosen = cloud.accounts.find((a) => a.id === cloud.account);
  const save = async (id: string, region: string | null) => {
    setBusy(true); setErr(null);
    try { onChange(await api.setProjectCloudAccount(pid, id || null, region)); }
    catch (e) {
      setErr(e instanceof ApiError && e.code === "not_allowed" ? "This project's owner may not use that account. An org admin decides who may, on Connections in the console." : errText(e));
    } finally { setBusy(false); }
  };
  // Another account starts from its own default region.
  const pick = async (id: string) => { if (!busy && id !== (cloud.account ?? "")) await save(id, null); };
  const pickRegion = async (r: string) => { if (!busy && cloud.account && r !== (cloud.region ?? "")) await save(cloud.account, r || null); };
  const fallback = chosen?.default_region;
  const region = cloud.region ?? "";
  const listed = !region || AWS_REGIONS.some(([c]) => c === region);
  return (
    <div className="flex min-w-0 max-w-full flex-col items-end gap-1.5">
      <Select value={cloud.account ?? ""} onValueChange={(v) => void pick(v)} disabled={busy} invalid={lost} aria-label="Cloud account" className="w-[280px] max-w-full" testid="cloud-account-pick">
        <option value="">None</option>
        {cloud.account && !known && <option value={cloud.account} disabled>An account that is no longer available</option>}
        {cloud.accounts.map((a) => <option key={a.id} value={a.id}>{cloudChoiceLabel(a)}</option>)}
      </Select>
      {chosen && chosen.provider === "aws" && (
        <Select value={region} onValueChange={(v) => void pickRegion(v)} disabled={busy} aria-label="AWS region" className="w-[280px] max-w-full" testid="cloud-region-pick">
          <option value="">{fallback ? `Default region (${regionLabel(fallback)})` : "No default region"}</option>
          {!listed && <option value={region}>{region}</option>}
          {AWS_REGIONS.map(([code]) => <option key={code} value={code}>{regionLabel(code)}</option>)}
        </Select>
      )}
      {lost && !err && <FormError>Agents can't reach this account any more. Pick another, or None.</FormError>}
      {err && <FormError>{err}</FormError>}
    </div>
  );
}
