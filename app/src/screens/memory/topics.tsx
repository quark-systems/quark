// One colour for each topic, the same in the Atlas, the River and a memory's detail. There are more
// topics than colours, so a topic's name is always written too.
import React from "react";
import { showFullTextWhenCut } from "../../ui";

const COLORS = ["var(--blue)", "var(--green)", "var(--yellow)", "var(--cyan)", "var(--red)",
  "color-mix(in srgb, var(--blue) 50%, var(--red))", "color-mix(in srgb, var(--yellow) 50%, var(--red))", "color-mix(in srgb, var(--green) 45%, var(--fg-dim))"];

export function topicColor(topics: string[], topic: string | null | undefined): string {
  const i = topic ? topics.indexOf(topic) : -1;
  return i < 0 ? "var(--fg-dim)" : COLORS[i % COLORS.length];
}

export function TopicMark({ topics, topic }: { topics: string[]; topic: string | null }) {
  return (
    <span className="mem-topic-mark">
      <i aria-hidden="true" style={{ background: topicColor(topics, topic) }} />
      <span className="ellipsis" onMouseEnter={showFullTextWhenCut}>{topic ?? "No topic yet"}</span>
    </span>
  );
}
