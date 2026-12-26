// Devices that signed in to this Quark with a code (`quarkd pair`), and the codes for new ones.
import { enc, req } from "./client";

export type DeviceKind = "phone" | "tablet" | "desktop" | "cli" | "browser";
export interface PairedDevice {
  id: string; name: string; kind: DeviceKind; paired_at: string; last_seen_at: string;
  /** Whether it is the one asking. */
  current: boolean;
}
/** A code one more device can sign in with, once. */
export interface PairingCode {
  code: string; expires_at: string;
  /** Where that device reaches this Quark, when it knows. */
  address?: string;
  link?: string;
  /** `link` as a QR code: an SVG path on a `size` by `size` grid. */
  qr?: { size: number; path: string };
}

export const pairingApi = {
  pairedDevices: () => req<PairedDevice[]>("GET", "/v1/paired-devices"),
  newPairingCode: () => req<PairingCode>("POST", "/v1/paired-devices/codes"),
  /** Signs this device in. A browser's sign-in comes as a cookie, so there is no token to keep. */
  pairDevice: (body: { code: string; name: string; kind: DeviceKind }) =>
    req<{ device: PairedDevice; token?: string }>("POST", "/v1/paired-devices/pair", body),
  endPairedDevice: (id: string) => req<void>("DELETE", `/v1/paired-devices/${enc(id)}`),
};
