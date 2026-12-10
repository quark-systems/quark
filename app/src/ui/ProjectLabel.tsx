// How a project is named anywhere in the app: its icon in its colour, then its name. Both read the
// project from the store by id, so a new icon, colour or name shows everywhere the moment it is
// saved (or a `project.updated` event lands), not only where the change was made.
import React from "react";
import type { Project } from "../api";
import { href } from "../nav";
import { useStore } from "../store";
import { ProjectIconMark } from "./projectIcons";
import { cx } from "./cx";
import { showFullTextWhenCut } from "./Fit";

/** The sizes a project label comes in: sm for meta lines and kickers, md for rows and cards,
 *  lg for the project's own header. */
export type ProjectLabelSize = "sm" | "md" | "lg";
const ICON_PX: Record<ProjectLabelSize, number> = { sm: 13, md: 16, lg: 20 };

/** A project's name as text, for places that cannot hold a mark (select options, search keys,
 *  aria labels): its name, else what the caller knows it by, else its id. */
export function projectName(projects: Record<string, Project>, id: string, fallback?: string | null): string {
  return projects[id]?.name ?? fallback ?? id;
}

/** A project's icon on its own, in its colour. */
export function ProjectMark({ project, size = "md" }: { project: string; size?: ProjectLabelSize }) {
  const p = useStore((s) => s.projects[project]);
  return <ProjectIconMark icon={p?.icon} color={p?.icon_color} size={ICON_PX[size]} />;
}

/** A project's icon and name. With `link` it opens the project. */
export function ProjectLabel({ project, size = "md", link, fallback, className, nameClassName, testid = "project-label" }: {
  /** The project's id. */
  project: string;
  size?: ProjectLabelSize;
  /** Make the label a link to the project's Agents tab. */
  link?: boolean;
  /** The name to show while the project isn't loaded (e.g. one the daemon sent beside the id). */
  fallback?: string | null;
  className?: string;
  /** Classes for the name only, e.g. a heading's font. */
  nameClassName?: string;
  testid?: string;
}) {
  const p = useStore((s) => s.projects[project]);
  const name = p?.name ?? fallback ?? project;
  const body = (
    <>
      <ProjectIconMark icon={p?.icon} color={p?.icon_color} size={ICON_PX[size]} />
      <span className={cx("min-w-0 truncate", nameClassName)} data-testid={`${testid}-name`} onMouseEnter={showFullTextWhenCut}>{name}</span>
    </>
  );
  const cls = cx("inline-flex min-w-0 max-w-full items-center align-middle", size === "lg" ? "gap-2" : "gap-1.5", className);
  return link
    ? <a className={cls} href={href({ name: "project", id: project })} data-testid={testid} data-project={project}>{body}</a>
    : <span className={cls} data-testid={testid} data-project={project}>{body}</span>;
}
