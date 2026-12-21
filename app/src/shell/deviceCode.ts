// A device sign-in code that arrived by link (`quark://device?control=…&code=…`): kept until the
// Connections screen shows its approve step.
import { useSyncExternalStore } from "react";
import { go } from "../nav";
import { DEVICE_CODE_EVENT, type DeviceCodeLink } from "../remote";

let pending: DeviceCodeLink | null = null;
const listeners = new Set<() => void>();

export function setDeviceCode(d: DeviceCodeLink | null) { pending = d; listeners.forEach((f) => f()); }
export function useDeviceCode(): DeviceCodeLink | null {
  return useSyncExternalStore((f) => { listeners.add(f); return () => { listeners.delete(f); }; }, () => pending);
}

/** Opens the approve step when a link brings a code. Returns the unsubscribe. */
export function watchDeviceLinks(): () => void {
  const on = (e: Event) => {
    const d = (e as CustomEvent<DeviceCodeLink>).detail;
    if (!d?.control || !d.code) return;
    setDeviceCode(d);
    go({ name: "connections" });
  };
  window.addEventListener(DEVICE_CODE_EVENT, on);
  return () => window.removeEventListener(DEVICE_CODE_EVENT, on);
}
