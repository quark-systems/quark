// One artifact in the Project's library: its kind, title, one-line summary, who made it, its
// version and when it last changed. The Library grid shows these; a click opens the artifact
// beside the coordinator.
import React from "react";
import type { LibraryKind } from "../api/artifacts";
import { cx } from "./cx";
import { Icon } from "./Icon";
import "../components/artifacts/artifacts.css";
import { ProjectLabel } from "./ProjectLabel";

export const KIND_LABEL: Record<LibraryKind, string> = {
  doc: "Document", page: "Page", diagram: "Diagram", image: "Image", data: "Data", file: "File",
};

/** The kind's icon in a tinted square. */
export function KindMark({ kind, size = 28 }: { kind: LibraryKind; size?: number }) {
  return (
    <span className={cx("artifact-mark", `artifact-mark-${kind}`)} style={{ width: size, height: size }} aria-hidden="true">
      <Icon name={kind} size={Math.round(size * 0.57)} />
    </span>
  );
}

export function ArtifactCard({ kind, title, summary, maker, project, version, updated, pinned, archived, href, onOpen, testid = "artifact-card" }: {
  kind: LibraryKind;
  title: React.ReactNode;
  summary?: React.ReactNode;
  /** Who made it, in words: the coordinator, a worker's task, or you. */
  maker: string;
  /** The project it belongs to, when the list spans projects: shown as its label before the maker. */
  project?: string;
  /** The current version number. */
  version: number;
  /** When it last changed, in words ("4m ago"). */
  updated: string;
  pinned?: boolean;
  archived?: boolean;
  href: string;
  /** Called instead of following `href` on a plain click. */
  onOpen?: () => void;
  testid?: string;
}) {
  return (
    <a href={href} className={cx("artifact-card", archived && "archived")} data-testid={testid} data-kind={kind}
      onClick={onOpen ? (e) => { if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return; e.preventDefault(); onOpen(); } : undefined}>
      <span className="artifact-card-head">
        <KindMark kind={kind} />
        <span className="artifact-card-type">{KIND_LABEL[kind]}</span>
        <span className="artifact-card-version">v{version}</span>
        {pinned && <span className="artifact-card-pin"><Icon name="pin" size={12} label="Pinned" /></span>}
      </span>
      <span className="artifact-card-title">{title}</span>
      {summary && <span className="artifact-card-summary">{summary}</span>}
      <span className="artifact-card-foot">
        <span className="flex min-w-0 items-center gap-1.5">
          {project && <><ProjectLabel project={project} size="sm" testid="artifact-card-project" className="shrink-0 max-w-[60%]" /><span aria-hidden="true">·</span></>}
          <span className="ellipsis">{maker}</span>
        </span>
        <span>{archived ? "Archived" : updated}</span>
      </span>
    </a>
  );
}
