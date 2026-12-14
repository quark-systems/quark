// The welcome on a Quark Cluster's home (the Setup-web-welcome board), for someone who has
// started no project here yet: pick a repository and go on to New project, or get the desktop
// app. A Cluster's machine is its admins' to look after, so a developer starts here rather than
// at Setup's machine checks.
import { useEffect, useState } from "react";
import { api, type Project } from "../api";
import { cloud, onCluster } from "../cloud";
import { go } from "../nav";
import { seedNewProject } from "../screens/NewProject";
import { Button } from "../ui";
import { PickedRepo, RepoPicker } from "./RepoPicker";

/** Where the desktop app is downloaded; only a macOS build is published so far. */
export const DESKTOP_DOWNLOAD = "https://github.com/quark-systems/quark/releases/latest";

/**
 * Whether to welcome someone: on a Cluster, when they own none of its Projects. `owners` maps
 * each Project to its owner's user id (null for none); `me` is the signed-in person's.
 */
export function shouldWelcome(cluster: boolean, me: string | null, owners: Record<string, string | null>): boolean {
  if (!cluster || !me) return false;
  return !Object.values(owners).includes(me);
}

/** The welcome, when it should show; nothing otherwise. */
export function ClusterWelcome({ projects }: { projects: Project[] }) {
  const cluster = onCluster();
  const [me, setMe] = useState<{ id: string; name: string } | null>(null);
  const [owners, setOwners] = useState<Record<string, string | null> | null>(null);
  const [githubIssue, setGithubIssue] = useState<string | null>(null);
  const ids = projects.map((p) => p.id).sort().join(",");

  useEffect(() => {
    if (!cluster) return;
    let live = true;
    cloud.me().then((r) => { if (live) setMe({ id: r.user.id, name: r.user.name || r.user.login || "" }); }).catch(() => {});
    api.setup().then((r) => {
      const gh = r.checks.find((c) => c.id === "gh_auth");
      if (live) setGithubIssue(gh && gh.status !== "ok" ? gh.detail : null);
    }).catch(() => {});
    return () => { live = false; };
  }, [cluster]);
  useEffect(() => {
    if (!cluster) return;
    let live = true;
    Promise.all(projects.map(async (p) => [p.id, (await api.projectOwner(p.id).catch(() => null))?.user_id ?? null] as const))
      .then((pairs) => { if (live) setOwners(Object.fromEntries(pairs)); });
    return () => { live = false; };
  }, [cluster, ids]);

  if (!owners || !shouldWelcome(cluster, me?.id ?? null, owners)) return null;
  return <Welcome name={me!.name} githubIssue={githubIssue} />;
}

function Welcome({ name, githubIssue }: { name: string; githubIssue: string | null }) {
  const [repos, setRepos] = useState<PickedRepo[]>([]);
  const next = () => { seedNewProject(repos); go({ name: "new" }); };
  return (
    <section className="cluster-welcome" data-testid="cluster-welcome">
      <h2 className="welcome-title">Welcome{name ? `, ${name}` : ""}</h2>
      <p className="faint">
        This is the Quark app, running on your team's Quark Cluster. Start a project from a repository; its agents
        keep working after you close this tab.
      </p>
      <div className="welcome-grid">
        <div className="welcome-card" data-testid="welcome-start">
          <h3>Start your first project</h3>
          <RepoPicker value={repos} localFolders={false} onChange={setRepos} />
          {githubIssue && (
            <div className="hint-line" data-testid="welcome-github">
              {githubIssue.charAt(0).toUpperCase() + githubIssue.slice(1).replace(/\.$/, "")}. Until then, paste any Git URL.
            </div>
          )}
          <div className="welcome-actions">
            <Button kind="primary" onClick={next} disabled={!repos.length}>Next</Button>
          </div>
        </div>
        <div className="welcome-card" data-testid="welcome-desktop">
          <h3>Prefer a desktop app?</h3>
          <p className="faint">Optional. The same projects, plus system notifications and projects that run on your own computer.</p>
          <div className="welcome-actions start">
            <a className="btn" href={DESKTOP_DOWNLOAD} target="_blank" rel="noreferrer">Download for macOS</a>
          </div>
        </div>
      </div>
    </section>
  );
}
