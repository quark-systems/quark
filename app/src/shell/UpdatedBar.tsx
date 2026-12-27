// Quark was updated while this page was open, and a part the page still needed went with the old
// version. The person picks when to reload: message boxes keep their text, an open form does not.
import React from "react";
import { useUpdated } from "../parts";
import { Banner, Button } from "../ui";

export function UpdatedBar() {
  if (!useUpdated()) return null;
  return (
    <div className="updated-bar">
      <Banner tone="info" title="Quark was updated." testid="quark-updated"
        action={<Button kind="primary" onClick={() => location.reload()}>Reload</Button>}>
        Reload this page to use the new version. Text in message boxes is kept; save anything else first.
      </Banner>
    </div>
  );
}
