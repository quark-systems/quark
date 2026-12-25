// The dock: on every screen but the Agents tab, a box that asks about what you are looking at.
// Enter starts a side chat about it, answered over the screen (QuickAsk), so the coordinator is not
// interrupted; ⌘/Ctrl+Enter sends the coordinator a message instead, which waits for its turn to end.
import React, { forwardRef, useState } from "react";
import { api } from "../api";
import { go, href } from "../nav";
import { useStore } from "../store";
import { useLabels } from "../persona";
import { errText } from "../util";
import { fromSlash } from "../commands";
import { runCommand } from "../components/CoordinatorCommand";
import { AttachButton, AttachmentList, Button, Icon, Kbd, ProjectLabel } from "../ui";
import { useAttachments, withAttachments } from "../attachments";
import { BeadText } from "../ui/BeadText";
import { sideCommand } from "../sideChat";
import { dockMessage, MOD, useAskContext } from "./askContext";
import { quickAsk } from "./QuickAsk";

export const Dock = forwardRef<HTMLInputElement>(function Dock(_, ref) {
  const { ctx, projectId, projects, setPicked } = useAskContext();
  const project = useStore((s) => (projectId ? s.projects[projectId] : undefined));
  const l = useLabels(projectId ?? "");
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [sent, setSent] = useState<{ to: string; queued: boolean } | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const coordinator = l.role("coordinator");
  const attach = useAttachments(projectId ?? undefined, `dock:${projectId}`);
  const filled = !!text.trim() || !!attach.items.length;

  const send = async (to: "side" | "coordinator") => {
    const t = text.trim();
    if (!filled || !projectId || sending || attach.uploading) return;
    setSending(true); setErr(null); setSent(null);
    // A slash command asks the coordinator for a catch up, status report or wrap up; it carries no context.
    const command = attach.items.length ? null : fromSlash(t);
    try {
      if (command) { await runCommand(projectId, command); setSent({ to: projectId, queued: false }); }
      else if (to === "side") {
        // `/side` asks for what Enter does here anyway.
        const q = withAttachments(sideCommand(t) ?? t, attach.items);
        if (!q) return;
        await quickAsk(projectId, q, ctx.anchor);
      } else {
        const r = await api.sendChat(projectId, dockMessage(withAttachments(t, attach.items), ctx), true);
        setSent({ to: projectId, queued: r?.state === "queued" });
      }
      setText(""); attach.clear();
    }
    catch (e) { setErr(errText(e)); }
    finally { setSending(false); }
  };

  // On a project's pages the dock names the project, as on a pull request it names that.
  const scope = !ctx.about && ctx.pinned ? project?.name ?? null : null;

  if (!projects.length) return null;
  return (
    <div className="dock" data-testid="dock">
      <AttachmentList className="dock-attachments" items={attach.items} uploading={attach.uploading} error={attach.error} onRemove={attach.remove} />
      <div className={"dock-box" + (attach.dragging ? " dropping" : "")} {...attach.dropProps}>
        <Icon name="side-chat" size={18} className="flex-none text-violet" />
        {ctx.about ? <span className="dock-about" data-testid="dock-about" title={ctx.about}>about <BeadText text={ctx.about} project={ctx.projectId} /></span>
          : scope ? <span className="dock-about" title={scope}>about <ProjectLabel project={projectId!} size="sm" /></span>
          : !ctx.pinned && projects.length > 1 && projectId ? (
            <select className="dock-project" aria-label="Project" value={projectId} onChange={(e) => setPicked(e.target.value)}>
              {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
            </select>
          ) : null}
        <input ref={ref} className="dock-input" aria-label="Ask on the side" value={text}
          placeholder={ctx.about ? "Ask about this on the side…" : "Ask anything on the side…"}
          title={`Enter starts a side chat; the ${coordinator} isn't interrupted. ${MOD}Enter sends it to the ${coordinator}.`}
          onChange={(e) => { setText(e.target.value); setSent(null); }} onPaste={attach.onPaste}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing) { e.preventDefault(); void send(e.metaKey || e.ctrlKey ? "coordinator" : "side"); }
            if (e.key === "Escape") (e.target as HTMLInputElement).blur();
          }} />
        <AttachButton onFiles={(f) => void attach.add(f)} disabled={!projectId} />
        {filled ? <>
          <Button className="dock-open" disabled={sending || attach.uploading > 0} onClick={() => void send("coordinator")} title={`${MOD}Enter`} data-testid="dock-send-coordinator">{`Send to ${coordinator}`}</Button>
          <Button kind="primary" className="dock-open" disabled={sending || attach.uploading > 0} onClick={() => void send("side")} title="Enter" data-testid="dock-ask">Ask</Button>
        </> : <>
          <Kbd keys={`${MOD}K`} />
          {projectId && <Button className="dock-open" onClick={() => go({ name: "project", id: projectId })}>Open</Button>}
        </>}
      </div>
      {(sent || err) && (
        <div className={"dock-note" + (err ? " bad" : "")} role="status" data-testid="dock-note">
          {err ?? <>{sent!.queued ? "Queued for" : "Sent to"} the {coordinator} of <ProjectLabel project={sent!.to} size="sm" />. <a href={href({ name: "project", id: sent!.to })}>See the conversation</a></>}
        </div>
      )}
    </div>
  );
});
