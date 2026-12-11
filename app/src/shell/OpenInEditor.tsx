// Open one of a project's folders in an editor or file manager.
//
// The folder is one of the project's repositories (`<workspace>/repos/<name>`, A to Z) or the whole
// project workspace. The button opens the folder last picked for this project (`localStorage`, per
// project), else the first repository, and always names it: "Open quark in <icon>".
// - In the web UI (or a plain browser), a split button: the main part is a link to the configured
//   web VSCodium URL (`QUARKD_EDITOR_URL`, default `/code/?folder={path}`) opening in a new tab,
//   and its menu picks the folder.
// - In the macOS desktop app (Tauri), a split button whose main part opens with the remembered app
//   (`localStorage`) and whose menu picks the folder and switches between installed desktop apps
//   (VSCodium, Finder; extensible to Cursor, IBM Bob, etc.). An uninstalled app appears grayed out
//   and navigates to Setup (`#/setup`) when clicked so the person can install it with Homebrew.
import React, { useEffect, useState } from "react";
import { type Project } from "../api";
import { go } from "../nav";
import { useCapabilities } from "../store";
import { Fit, Menu, type MenuAction, type MenuGroup } from "../ui";
import { scopedKey } from "../connections";

export type DesktopAppId = "vscodium" | "finder";

export interface DesktopTarget {
  id: DesktopAppId;
  label: string;
  /** Setup check id to direct to when not installed. */
  setupCheckId?: string;
}

// Add future desktop targets (e.g. Cursor, IBM Bob) here and in `app/src-tauri/src/lib.rs`.
export const DESKTOP_TARGETS: readonly DesktopTarget[] = [
  { id: "vscodium", label: "VSCodium", setupCheckId: "vscodium" },
  { id: "finder", label: "Finder" },
];

const LAST_APP_KEY = "quark.openInApp";

interface TauriInternals {
  invoke?: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

export interface DesktopOpenerBridge {
  availableApps: () => Promise<string[]>;
  openInApp: (path: string, app: DesktopAppId) => Promise<void>;
}

declare global {
  interface Window {
    /** Test seam: stands in for the Tauri desktop app opener commands in tests. */
    __quarkDesktopOpener?: DesktopOpenerBridge;
  }
}

export function isDesktopApp(): boolean {
  if (typeof window === "undefined") return false;
  if (window.__quarkDesktopOpener) return true;
  const tauri = window.__TAURI_INTERNALS__ as TauriInternals | undefined;
  return typeof tauri?.invoke === "function";
}

function desktopBridge(): DesktopOpenerBridge | null {
  if (typeof window === "undefined") return null;
  if (window.__quarkDesktopOpener) return window.__quarkDesktopOpener;
  const tauri = window.__TAURI_INTERNALS__ as TauriInternals | undefined;
  if (typeof tauri?.invoke !== "function") return null;
  const invoke = tauri.invoke.bind(tauri);
  return {
    availableApps: () => invoke<string[]>("available_desktop_apps"),
    openInApp: (path, app) => invoke<void>("open_workspace_in_app", { path, app }),
  };
}

export function readLastDesktopApp(): DesktopAppId | null {
  try {
    const raw = localStorage.getItem(LAST_APP_KEY);
    if (DESKTOP_TARGETS.some((t) => t.id === raw)) return raw as DesktopAppId;
  } catch { /* storage unavailable */ }
  return null;
}

export function writeLastDesktopApp(app: DesktopAppId) {
  try { localStorage.setItem(LAST_APP_KEY, app); } catch { /* storage unavailable */ }
}

/** Picks the primary desktop target: remembered choice if installed, else first installed, else Finder. */
export function resolvePrimaryDesktopApp(
  remembered: DesktopAppId | null,
  available: ReadonlySet<string>,
): DesktopAppId {
  if (remembered && available.has(remembered)) return remembered;
  const firstInstalled = DESKTOP_TARGETS.find((t) => available.has(t.id));
  return firstInstalled?.id ?? "finder";
}

/** The id of the whole-project entry; repository ids are their names, which never start with `.`. */
export const WHOLE_PROJECT = ".project";

/** A folder the button can open: a repository, or the whole project workspace. */
export interface OpenFolder {
  id: string;
  /** Menu label: the repository's name, or "Whole project". */
  label: string;
  /** Button label after "Open": the repository's name, or "whole project". */
  short: string;
  path: string;
}

/** A repository's folder name: its recorded name, else the last segment of its URL without `.git`, as the daemon names it. */
export function repoFolderName(repo: { url: string; name?: string | null }): string | null {
  const name = repo.name?.trim();
  if (name) return name;
  const last = repo.url.trim().replace(/\/+$/, "").split(/[/:]/).pop() ?? "";
  return last.replace(/\.git$/, "") || null;
}

/** The folders of a project: its repositories A to Z, then the whole project. Empty without a workspace. */
export function projectFolders(project: Pick<Project, "workspace_path" | "repos">): OpenFolder[] {
  const root = project.workspace_path?.trim().replace(/\/+$/, "");
  if (!root) return [];
  const names = [...new Set((project.repos ?? []).map(repoFolderName).filter((n): n is string => !!n))]
    .sort((a, b) => a.localeCompare(b, undefined, { sensitivity: "base", numeric: true }) || (a < b ? -1 : 1));
  return [
    ...names.map((n) => ({ id: n, label: n, short: n, path: `${root}/repos/${n}` })),
    { id: WHOLE_PROJECT, label: "Whole project", short: "whole project", path: root },
  ];
}

const folderKey = (projectId: string) => scopedKey(`openInFolder.${projectId}`);

export function readLastFolder(projectId: string): string | null {
  try { return localStorage.getItem(folderKey(projectId)); } catch { return null; }
}

export function writeLastFolder(projectId: string, folderId: string) {
  try { localStorage.setItem(folderKey(projectId), folderId); } catch { /* storage unavailable */ }
}

/** The folder the button opens: the remembered one if the project still has it, else the first (its first repository). */
export function resolveFolder(remembered: string | null, folders: readonly OpenFolder[]): OpenFolder | undefined {
  return folders.find((f) => f.id === remembered) ?? folders[0];
}

export function buildEditorUrl(template: string, workspacePath: string): string {
  if (template.includes("://file/")) {
    const encodedPath = workspacePath.split("/").map(encodeURIComponent).join("/");
    return template.replace("://file/{path}", `://file/${encodedPath.replace(/^\/+/, "")}`)
      .replaceAll("{path}", encodedPath);
  }
  return template.replaceAll("{path}", encodeURIComponent(workspacePath));
}

/** VSCodium ribbon logo mark (monochrome, inherits `currentColor`). */
export function VscodiumIcon({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M17.5 3.2L8.4 12l9.1 8.8 3.3-1.6V4.8l-3.3-1.6z" />
      <path d="M17.5 3.2v17.6" />
      <path d="M3.2 8.2L8.4 12l-5.2 3.8" />
    </svg>
  );
}

/** macOS Finder mark (monochrome, inherits `currentColor`). */
export function FinderIcon({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="3" y="3" width="18" height="18" rx="4" />
      <path d="M12.5 3c-1.3 3.4-1.7 6.3-1.5 9.2h2.2c-.3 2.7-.6 5.6-1.2 8.8" />
      <path d="M8.5 9.5v1.5M15.5 9.5v1.5" />
      <path d="M8.2 15.5c1.1 1 2.4 1.5 3.8 1.5s2.7-.5 3.8-1.5" />
    </svg>
  );
}

function targetIcon(id: DesktopAppId, size = 14): React.ReactNode {
  return id === "vscodium" ? <VscodiumIcon size={size} /> : <FinderIcon size={size} />;
}

const CHEVRON_DOWN = (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <polyline points="6 9 12 15 18 9" />
  </svg>
);

function folderGroup(folders: readonly OpenFolder[], current: OpenFolder, pick: (f: OpenFolder) => void): MenuGroup {
  return {
    label: "Folder",
    actions: folders.map((f) => ({
      label: f.label,
      detail: f.id === current.id ? "Default" : undefined,
      testid: f.id === WHOLE_PROJECT ? "open-in-whole-project" : `open-in-folder-${f.id}`,
      onSelect: () => pick(f),
    })),
  };
}

/** "Open <folder> in <icon>", the folder name cut short when long. */
function MainLabel({ folder, icon }: { folder: OpenFolder; icon: React.ReactNode }) {
  return (
    <>
      <span>Open</span>
      <Fit className="ph-open-folder" testid="open-in-folder">{folder.short}</Fit>
      <span>in</span>
      {icon}
    </>
  );
}

export function OpenInEditor({ project }: { project: Pick<Project, "id" | "workspace_path" | "repos"> }) {
  const caps = useCapabilities();
  // Local apps open only folders on this computer: a Local connection whose daemon says its paths are local.
  const desktop = !!caps.local_paths && isDesktopApp();
  const [available, setAvailable] = useState<Set<string>>(() => new Set(["finder"]));
  const [remembered, setRemembered] = useState<DesktopAppId | null>(() => readLastDesktopApp());
  const [rememberedFolder, setRememberedFolder] = useState<string | null>(() => readLastFolder(project.id));

  useEffect(() => { setRememberedFolder(readLastFolder(project.id)); }, [project.id]);

  useEffect(() => {
    if (!desktop) return;
    const bridge = desktopBridge();
    if (!bridge) return;
    let live = true;
    bridge.availableApps().then((list) => {
      if (live) setAvailable(new Set(list));
    }).catch(() => { /* keep Finder fallback */ });
    return () => { live = false; };
  }, [desktop]);

  const folders = projectFolders(project);
  const folder = resolveFolder(rememberedFolder, folders);
  if (!folder) return null;
  const rememberFolder = (f: OpenFolder) => {
    writeLastFolder(project.id, f.id);
    setRememberedFolder(f.id);
  };
  // A project without repositories has only the whole project to open, so it gets no Folder section.
  const withFolders = folders.length > 1;

  // Desktop app (macOS Tauri): split button remembering last choice, with uninstalled apps grayed out -> Setup.
  if (desktop) {
    const primaryId = resolvePrimaryDesktopApp(remembered, available);
    const primary = DESKTOP_TARGETS.find((t) => t.id === primaryId) ?? DESKTOP_TARGETS[0];
    const openWith = (id: DesktopAppId, target: OpenFolder = folder) => {
      const bridge = desktopBridge();
      if (!bridge) return;
      writeLastDesktopApp(id);
      setRemembered(id);
      void bridge.openInApp(target.path, id).catch((e) => { console.error("open in", id, "failed:", e); });
    };
    const actions: MenuAction[] = DESKTOP_TARGETS.map((t) => {
      const installed = available.has(t.id);
      if (!installed) {
        return {
          label: t.label,
          icon: targetIcon(t.id, 15),
          detail: "Install in Setup",
          muted: true,
          testid: `open-in-option-${t.id}`,
          onSelect: () => go({ name: "setup" }),
        };
      }
      return {
        label: t.label,
        icon: targetIcon(t.id, 15),
        detail: primaryId === t.id ? "Default" : undefined,
        testid: `open-in-option-${t.id}`,
        onSelect: () => openWith(t.id),
      };
    });
    const groups: MenuGroup[] = [
      ...(withFolders ? [folderGroup(folders, folder, (f) => { rememberFolder(f); openWith(primary.id, f); })] : []),
      { label: "Open with", actions },
    ];

    return (
      <div className="ph-split" data-testid="open-in-split">
        <button
          type="button"
          className="ph-split-main"
          data-testid="open-in-primary"
          aria-label={`Open ${folder.short} in ${primary.label}`}
          title={`Open ${folder.path} in ${primary.label}`}
          onClick={() => openWith(primary.id)}
        >
          <MainLabel folder={folder} icon={targetIcon(primary.id, 14)} />
        </button>
        <Menu
          label="Open project folder with"
          align="end"
          groups={groups}
          trigger={
            <button
              type="button"
              className="ph-split-more"
              data-testid="open-in-menu"
              aria-label="Choose folder and app to open"
              title="Choose folder and app to open"
            >
              {CHEVRON_DOWN}
            </button>
          }
        />
      </div>
    );
  }

  // Web UI / plain browser: open web VSCodium in a new tab with "Open <folder> in <VSCodium logo>".
  const editorTpl = caps.editor_url_template?.trim();
  if (!editorTpl) return null;
  const urlFor = (f: OpenFolder) => buildEditorUrl(editorTpl, f.path);
  const editorUrl = urlFor(folder);
  const openInNewTab = /^(https?:\/\/|\/)/.test(editorUrl);
  const openFolder = (f: OpenFolder) => {
    rememberFolder(f);
    const url = urlFor(f);
    if (/^(https?:\/\/|\/)/.test(url)) window.open(url, "_blank", "noopener,noreferrer");
    else window.location.href = url;
  };
  const link = (
    <a
      href={editorUrl}
      className={withFolders ? "ph-split-main" : "ph-settings ph-open-in"}
      data-testid="open-in-vscode"
      aria-label={`Open ${folder.short} in VSCodium`}
      title={`Open ${folder.path} in VSCodium`}
      {...(openInNewTab ? { target: "_blank", rel: "noopener noreferrer" } : {})}
    >
      <MainLabel folder={folder} icon={<VscodiumIcon size={14} />} />
    </a>
  );
  if (!withFolders) return link;
  return (
    <div className="ph-split" data-testid="open-in-split">
      {link}
      <Menu
        label="Open project folder"
        align="end"
        groups={[folderGroup(folders, folder, openFolder)]}
        trigger={
          <button
            type="button"
            className="ph-split-more"
            data-testid="open-in-menu"
            aria-label="Choose folder to open"
            title="Choose folder to open"
          >
            {CHEVRON_DOWN}
          </button>
        }
      />
    </div>
  );
}
