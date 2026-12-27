// Deciding a proposed memory from a card, wherever the card is shown.
import { api, type MemoryProposal, NotAvailable } from "./api";
import { upsertMemoryProposal } from "./store";
import { errText, savedUser } from "./util";

/** Keeps or discards `m` and records the answer in the store; resolves to what went wrong, or null. */
export async function decideMemory(m: MemoryProposal, keep: boolean): Promise<string | null> {
  const by = savedUser().trim() || null;
  try {
    upsertMemoryProposal(keep
      ? await api.acceptMemoryProposal(m.project_id, m.id, { decided_by: by })
      : await api.rejectMemoryProposal(m.project_id, m.id, { decided_by: by }));
    return null;
  } catch (e) {
    return e instanceof NotAvailable ? "This version of Quark can't decide memories here." : errText(e);
  }
}
