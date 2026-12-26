// Something Quark says about the conversation where it happened, such as that a crash may have
// undone what comes before.
import { memo } from "react";
import type { TranscriptItem } from "../../api";
import { rise, useTranscript } from "./context";
import { Icon } from "./Icon";

export const NoticeRow = memo(function NoticeRow({ notice }: { notice: TranscriptItem }) {
  const { freshAfter } = useTranscript();
  return (
    <div className={"tx-compact tx-notice" + rise(notice.id, freshAfter)} role="note" data-testid="transcript-notice">
      <div className="tx-compact-head">
        <span className="tx-compact-mark" aria-hidden="true"><Icon kind="warning" /></span>
        <div className="tx-compact-body"><div className="tx-compact-facts">{notice.text}</div></div>
      </div>
    </div>
  );
});
