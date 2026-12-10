// Text that writes itself in when it changes, a letter at a time with a caret, the way a side
// chat's title appears once the chat names itself. The first value shows at once, and so does
// every value under prefers-reduced-motion.
import React, { useEffect, useRef, useState } from "react";

const STEP_MS = 28;

function reducedMotion(): boolean {
  return typeof window !== "undefined" && !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
}

export function WriteOn({ text }: { text: string }) {
  const [shown, setShown] = useState(text);
  const last = useRef(text);
  useEffect(() => {
    if (text === last.current) return;
    last.current = text;
    if (reducedMotion()) { setShown(text); return; }
    let n = 0;
    setShown("");
    const t = window.setInterval(() => {
      n += 1;
      setShown(text.slice(0, n));
      if (n >= text.length) window.clearInterval(t);
    }, STEP_MS);
    return () => window.clearInterval(t);
  }, [text]);
  const writing = shown !== text;
  return (
    <>
      <span className={writing ? "cursor-blink" : undefined} aria-hidden={writing || undefined}>{shown}</span>
      {writing && <span className="ui-sr">{text}</span>}
    </>
  );
}
