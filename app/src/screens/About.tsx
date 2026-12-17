// About: exactly which Quark this is. The app, the quarkd it talks to and, on a Quark Cluster, Quark Cloud each say
// their version; a build after a release says how many changes after it and links them, so a build of main or a
// Quark Cloud deploy is never taken for the release it follows. Copy details puts all of it on the clipboard for a
// bug report.
import React, { useEffect, useState } from "react";
import { useStore } from "../store";
import { onCluster, cloud, type CloudHealth } from "../cloud";
import { APP_BUILD, buildText, changesUrl, commitUrl, parseVersion, releaseUrl, type BuildView } from "../build";
import { Button, ProductMark } from "../ui";
import { SettingGroup, SettingRow } from "../ui/SettingRow";

function Version({ name, b, testid }: { name: string; b: BuildView; testid: string }) {
  const changes = changesUrl(b);
  return (
    <SettingRow title={name} testid={testid}
      help={<>
        <span className="font-mono text-fg" data-testid={`${testid}-version`}>{b.version}</span>
        {" · "}{buildText(b)}
      </>}
      control={<>
        {changes && <a className="text-link" href={changes} target="_blank" rel="noreferrer">What changed</a>}
        {b.commit && <a className="text-link font-mono" href={commitUrl(b.commit)} target="_blank" rel="noreferrer" title="The commit it was made from">{b.commit.slice(0, 7)}</a>}
        {!b.commit && <a className="text-link" href={releaseUrl(b)} target="_blank" rel="noreferrer">Release notes</a>}
      </>} />
  );
}

const fromCloud = (h: CloudHealth): BuildView => h.build
  ? { version: h.build.version, release: h.build.release, commit: h.build.commit ?? null, commitsAfter: h.build.commits_after ?? null, dirty: !!h.build.dirty }
  : parseVersion(h.version);

export function About() {
  const health = useStore((s) => s.health);
  const cluster = onCluster();
  const [cloudBuild, setCloudBuild] = useState<BuildView | null>(null);
  const [copied, setCopied] = useState(false);
  useEffect(() => { if (cluster) cloud.health().then((h) => setCloudBuild(fromCloud(h)), () => setCloudBuild(null)); }, [cluster]);

  const daemon = health ? parseVersion(health.build ?? health.version) : null;
  const daemonName = cluster ? "Quark Cluster" : "quarkd";
  const lines = [
    `Quark app ${APP_BUILD.version}`,
    daemon && `${daemonName} ${daemon.version}`,
    cloudBuild && `Quark Cloud ${cloudBuild.version}`,
    typeof navigator !== "undefined" ? navigator.userAgent : null,
  ].filter(Boolean).join("\n");
  const copy = async () => { await navigator.clipboard.writeText(lines); setCopied(true); setTimeout(() => setCopied(false), 1500); };

  return (
    <>
      <div className="header"><h1>About Quark</h1></div>
      <div className="screen scroll">
        <div className="mx-auto flex w-full max-w-[720px] flex-col gap-6 p-6" data-testid="about">
          <div className="flex items-center gap-3">
            <ProductMark size={36} />
            <div className="flex min-w-0 flex-col">
              <span className="font-sans text-[20px] font-semibold text-fg">Quark</span>
              <span className="font-sans text-s text-dim">Agents that build your projects, with you in charge.</span>
            </div>
            <span className="flex-1" />
            <Button onClick={copy} data-testid="about-copy">{copied ? "Copied" : "Copy details"}</Button>
          </div>
          <SettingGroup title="Versions" question="What is running right now" testid="about-versions">
            <Version name="Quark app" b={APP_BUILD} testid="about-app" />
            {daemon ? <Version name={daemonName} b={daemon} testid="about-daemon" />
              : <SettingRow title={daemonName} help="Not connected" testid="about-daemon" />}
            {cloudBuild && <Version name="Quark Cloud" b={cloudBuild} testid="about-cloud" />}
          </SettingGroup>
          {daemon && daemon.version !== APP_BUILD.version && !cluster && (
            <p className="m-0 font-sans text-s text-dim" data-testid="about-mismatch">
              The app and quarkd come from different versions. Restart Quark after an update, or build both from the same checkout.
            </p>
          )}
          <p className="m-0 font-sans text-s text-dim">
            Quark is open source under the MIT license. <a className="text-link" href="https://github.com/quark-systems/quark/blob/main/CHANGELOG.md" target="_blank" rel="noreferrer">Changelog</a>
          </p>
        </div>
      </div>
    </>
  );
}
