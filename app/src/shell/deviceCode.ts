// Codes that arrived by link, kept until the Connections screen shows their step: a device to
// approve on Quark Cloud (`quark://device?control=…&code=…`), or a Quark to sign this computer in
// to (`quark://pair?address=…&code=…`).
import { useSyncExternalStore } from "react";
import { go } from "../nav";
import { DEVICE_CODE_EVENT, type DeviceCodeLink, PAIR_EVENT, type PairLink } from "../remote";

function held<T>() {
  let value: T | null = null;
  const listeners = new Set<() => void>();
  return {
    set: (v: T | null) => { value = v; listeners.forEach((f) => f()); },
    use: () => useSyncExternalStore((f) => { listeners.add(f); return () => { listeners.delete(f); }; }, () => value),
  };
}
const device = held<DeviceCodeLink>();
const pair = held<PairLink>();
export const setDeviceCode = device.set;
export const useDeviceCode = device.use;
export const setPairLink = pair.set;
export const usePairLink = pair.use;

/** Opens the right step when a link brings a code. Returns the unsubscribe. */
export function watchDeviceLinks(): () => void {
  const onDevice = (e: Event) => {
    const d = (e as CustomEvent<DeviceCodeLink>).detail;
    if (!d?.control || !d.code) return;
    device.set(d);
    go({ name: "connections" });
  };
  const onPair = (e: Event) => {
    const d = (e as CustomEvent<PairLink>).detail;
    if (!d?.address || !d.code) return;
    pair.set(d);
    go({ name: "connections", id: "add" });
  };
  window.addEventListener(DEVICE_CODE_EVENT, onDevice);
  window.addEventListener(PAIR_EVENT, onPair);
  return () => {
    window.removeEventListener(DEVICE_CODE_EVENT, onDevice);
    window.removeEventListener(PAIR_EVENT, onPair);
  };
}
