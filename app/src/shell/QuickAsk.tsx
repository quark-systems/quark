// The quick ask (⌘⇧K): a question from any screen, answered in a side chat over it. The coordinator is
// not interrupted. It knows what is on screen; the answer, follow-ups and briefs are the side chat's
// own view, and the chat is kept in the Chats tab like any other. The dock opens it on its answer.
import React, { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Dialog as RDialog } from "radix-ui";
import { api, type SideChatAnchor } from "../api";
import { useDraft } from "../drafts";
import { onNewSignin, putSideChat } from "../store";
import { errText } from "../util";
import { useLabels } from "../persona";
import { Composer } from "../components/Composer";
import { openChat } from "../components/sidechat/ChatsPanel";
import { SideChatView } from "../components/sidechat/SideChatView";
import { BeadText, Button, Icon, IconButton, ProjectLabel } from "../ui";
import { useLostEscape } from "../ui/useLostEscape";
import { useAskContext } from "./askContext";

/** Closed, asking, or showing the side chat that answers. */
type Shown = { chat?: { project: string; id: string } } | null;
let shown: Shown = null;
const listeners = new Set<() => void>();
onNewSignin(() => show(null));
function show(s: Shown) { shown = s; for (const l of listeners) l(); }

export const isQuickAskOpen = () => shown !== null;
export const closeQuickAsk = () => { if (shown) show(null); };
export const toggleQuickAsk = () => show(shown ? null : {});

/** Starts a side chat with `text`, about `anchor`, and shows its answer over the screen. */
export async function quickAsk(project: string, text: string, anchor?: SideChatAnchor | null) {
  const c = await api.startSideChat(project, { text, anchor: anchor ?? undefined });
  putSideChat(c);
  show({ chat: { project, id: c.id } });
}

/** Mounted once, over every screen. */
export function QuickAsk() {
  const now = useSyncExternalStore((l) => { listeners.add(l); return () => { listeners.delete(l); }; }, () => shown);
  // Mounted always, so it knows the last project you were in.
  const ask = useAskContext();
  const content = useRef<HTMLDivElement>(null);
  const chat = now?.chat;
  // An Escape in the instant a list of choices in the side chat closes
  // reaches no Radix layer; take it when nobody else did.
  useLostEscape(!!now, closeQuickAsk, content);
  // A link in the answer opens its screen.
  useEffect(() => {
    if (!now) return;
    window.addEventListener("hashchange", closeQuickAsk);
    return () => window.removeEventListener("hashchange", closeQuickAsk);
  }, [now]);
  // The question's box is gone once the chat shows; its own box takes the focus.
  useEffect(() => {
    if (!chat) return;
    const t = window.setInterval(() => {
      const box = content.current?.querySelector("textarea");
      if (box) { box.focus(); window.clearInterval(t); }
    }, 50);
    return () => window.clearInterval(t);
  }, [chat]);
  if (!now || !ask.projects.length) return null;
  return (
    <RDialog.Root open onOpenChange={(o) => { if (!o) closeQuickAsk(); }}>
      <RDialog.Portal>
        <RDialog.Overlay className="fixed inset-0 z-50 flex items-start justify-center bg-[var(--scrim)] px-4 pt-[12vh] pb-4">
          <RDialog.Content ref={content} aria-describedby={undefined} data-testid="quick-ask"
            onOpenAutoFocus={(e) => { e.preventDefault(); content.current?.querySelector("textarea")?.focus(); }}
            className="box-border flex max-h-full w-[640px] max-w-full flex-col overflow-hidden rounded-l border border-line-2 bg-popover font-sans text-control text-fg shadow-popover outline-none">
            <div className="flex min-w-0 flex-none items-center gap-2 py-2 pr-2 pl-4">
              <Icon name="side-chat" size={16} className="flex-none text-violet" />
              <RDialog.Title className="m-0 flex-none font-sans text-m font-semibold">Quick ask</RDialog.Title>
              {chat && <span className="min-w-0 truncate text-s text-dim"><ProjectLabel project={chat.project} size="sm" /></span>}
              <span className="ml-auto" />
              {chat && <Button kind="quiet" onClick={() => { closeQuickAsk(); openChat(chat.project, chat.id); }} data-testid="quick-ask-open">Open in Chats</Button>}
              <IconButton label="Close" onClick={closeQuickAsk}><Icon name="close" size={14} /></IconButton>
            </div>
            {chat
              ? <div className="flex h-[70vh] min-h-0 flex-col border-0 border-t border-solid border-line bg-surface-1"><SideChatView key={chat.id} pid={chat.project} id={chat.id} /></div>
              : <AskBox {...ask} />}
          </RDialog.Content>
        </RDialog.Overlay>
      </RDialog.Portal>
    </RDialog.Root>
  );
}

function AskBox({ ctx, projectId, projects, setPicked }: ReturnType<typeof useAskContext>) {
  const [text, setText] = useDraft("quick-ask");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [aboutOn, setAboutOn] = useState(true);
  const l = useLabels(projectId ?? "");
  const send = async () => {
    const t = text.trim();
    if (!t || !projectId || busy) return;
    setBusy(true); setErr(null);
    try { await quickAsk(projectId, t, aboutOn ? ctx.anchor : null); setText(""); } catch (e) { setErr(errText(e)); setBusy(false); }
  };
  return (
    <>
      <Composer value={text} onChange={setText} onSend={() => void send()} sending={busy} label="Ask on the side"
        placeholder={ctx.about && aboutOn ? "Ask about this on the side…" : "Ask anything on the side…"}
        tools={ctx.about
          ? <button type="button" className={"composer-tool about-chip" + (aboutOn ? " on" : "")} aria-pressed={aboutOn} onClick={() => setAboutOn(!aboutOn)} data-testid="quick-ask-about"
              title={aboutOn ? `The side chat is about ${ctx.about}. Click to ask without it.` : `Click to ask about ${ctx.about}`}>
              <span className="composer-tool-label ellipsis">{aboutOn ? "About " : "Not about "}<BeadText text={ctx.about} project={projectId} /></span>{aboutOn && <span aria-hidden="true"> ×</span>}
            </button>
          : !ctx.pinned && projects.length > 1 && projectId
            ? <select className="dock-project" aria-label="Project" value={projectId} onChange={(e) => setPicked(e.target.value)}>
                {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
              </select>
            : projectId ? <span className="min-w-0 truncate text-s text-dim">in <ProjectLabel project={projectId} size="sm" /></span> : null}
        hint={busy ? "Asking…" : <><kbd>↵</kbd> asks · the {l.role("coordinator")} isn't interrupted</>} />
      {err && <p className="m-0 px-4 pb-3 text-s text-danger-fg" role="alert">{err}</p>}
    </>
  );
}
