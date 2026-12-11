import { afterEach, describe, expect, it } from "vitest";
import { buildEditorUrl } from "./ProjectHeader";
import {
  projectFolders,
  readLastFolder,
  repoFolderName,
  resolveFolder,
  WHOLE_PROJECT,
  writeLastFolder,
  readLastDesktopApp,
  resolvePrimaryDesktopApp,
  writeLastDesktopApp,
} from "./OpenInEditor";

afterEach(() => {
  try { localStorage.clear(); } catch { /* node without storage */ }
});

describe("buildEditorUrl", () => {
  it("preserves slashes and encodes path segments for ://file/ schemes", () => {
    expect(buildEditorUrl("vscodium://file/{path}", "/Users/me/my ws/proj")).toBe(
      "vscodium://file/Users/me/my%20ws/proj",
    );
    expect(buildEditorUrl("vscode://file/{path}", "/home/jesse/quark")).toBe(
      "vscode://file/home/jesse/quark",
    );
  });

  it("uses encodeURIComponent for query-parameter templates", () => {
    expect(buildEditorUrl("/code/?folder={path}", "/home/jesse/my ws")).toBe(
      "/code/?folder=%2Fhome%2Fjesse%2Fmy%20ws",
    );
  });
});

describe("desktop open-in preference", () => {
  it("prefers the remembered app when installed, otherwise falls back to first installed", () => {
    const both = new Set(["vscodium", "finder"]);
    const finderOnly = new Set(["finder"]);

    expect(resolvePrimaryDesktopApp("finder", both)).toBe("finder");
    expect(resolvePrimaryDesktopApp("vscodium", both)).toBe("vscodium");
    expect(resolvePrimaryDesktopApp(null, both)).toBe("vscodium");
    expect(resolvePrimaryDesktopApp("vscodium", finderOnly)).toBe("finder");
    expect(resolvePrimaryDesktopApp(null, finderOnly)).toBe("finder");
  });

  it("persists and restores valid desktop app choices", () => {
    const store = new Map<string, string>();
    Object.defineProperty(globalThis, "localStorage", {
      value: {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => { store.set(k, v); },
        clear: () => store.clear(),
      },
      configurable: true,
    });
    expect(readLastDesktopApp()).toBeNull();
    writeLastDesktopApp("finder");
    expect(readLastDesktopApp()).toBe("finder");
    writeLastDesktopApp("vscodium");
    expect(readLastDesktopApp()).toBe("vscodium");
  });
});

describe("open-in folders", () => {
  const project = {
    workspace_path: "/Users/me/.quark/projects/p1/",
    repos: [
      { url: "https://github.com/acme/zeta.git", name: "zeta" },
      { url: "git@github.com:acme/Alpha.git" },
      { url: "https://github.com/acme/beta.git", name: "beta" },
      { url: "https://github.com/acme/repo10.git", name: "repo10" },
      { url: "https://github.com/acme/repo9.git", name: "repo9" },
    ],
  };

  it("lists repositories A to Z under repos/, then the whole project", () => {
    const folders = projectFolders(project);
    expect(folders.map((f) => f.label)).toEqual(["Alpha", "beta", "repo9", "repo10", "zeta", "Whole project"]);
    expect(folders[0].path).toBe("/Users/me/.quark/projects/p1/repos/Alpha");
    expect(folders.at(-1)).toMatchObject({ id: WHOLE_PROJECT, short: "whole project", path: "/Users/me/.quark/projects/p1" });
  });

  it("offers only the whole project without repositories, and nothing without a workspace", () => {
    expect(projectFolders({ workspace_path: "/w", repos: [] }).map((f) => f.id)).toEqual([WHOLE_PROJECT]);
    expect(projectFolders({ workspace_path: null, repos: project.repos })).toEqual([]);
  });

  it("names an unnamed repository from its URL", () => {
    expect(repoFolderName({ url: "https://github.com/acme/prism.git/" })).toBe("prism");
    expect(repoFolderName({ url: "/Users/me/src/local-repo" })).toBe("local-repo");
    expect(repoFolderName({ url: "x", name: " named " })).toBe("named");
  });

  it("opens the remembered folder, else the first repository", () => {
    const folders = projectFolders(project);
    expect(resolveFolder(null, folders)?.id).toBe("Alpha");
    expect(resolveFolder("zeta", folders)?.id).toBe("zeta");
    expect(resolveFolder(WHOLE_PROJECT, folders)?.id).toBe(WHOLE_PROJECT);
    expect(resolveFolder("removed-repo", folders)?.id).toBe("Alpha");
    expect(resolveFolder(null, projectFolders({ workspace_path: "/w" }))?.id).toBe(WHOLE_PROJECT);
  });

  it("remembers the folder per project", () => {
    const store = new Map<string, string>();
    Object.defineProperty(globalThis, "localStorage", {
      value: {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => { store.set(k, v); },
        clear: () => store.clear(),
      },
      configurable: true,
    });
    writeLastFolder("p1", "zeta");
    writeLastFolder("p2", WHOLE_PROJECT);
    expect(readLastFolder("p1")).toBe("zeta");
    expect(readLastFolder("p2")).toBe(WHOLE_PROJECT);
    expect(readLastFolder("p3")).toBeNull();
  });
});
