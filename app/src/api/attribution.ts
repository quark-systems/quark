// Who started work and who is accountable for it, as a snapshot from the first start.
// Shapes follow api/openapi.json: a person is `{ id, name, proof }`. `id`
// is opaque and the same for the same person on one Quark: it only tells whether
// two entries are the same person, and is never shown. Hand-written like the
// other API types in this folder. Values are strings, not unions: the daemon
// may add a kind, source or proof, and the app must accept it without breaking.
export interface PersonSnapshot {
  /** Opaque; the same for the same person on one Quark. Never shown. */
  id: string;
  name?: string | null;
  proof: string;
}

export interface StartedBy {
  kind: string;
  ref?: string | null;
  person?: PersonSnapshot | null;
}

export interface Accountable {
  source: string;
  person?: PersonSnapshot | null;
}
