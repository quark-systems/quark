// Quark Cloud from the desktop app: sign in, list the data planes it reaches, and get the
// tokens their cores take. The desktop shell does
// the sign-in and holds the refresh token (src-tauri/src/remote.rs); this module only
// calls it. A plain browser has no shell, so there it is not offered.
import { daemonUrl, forgetDeviceToken, remoteConnection, sameAddress, setDeviceTokenSource, setTokenSource, windowLabel, type DataPlaneToken, type RemoteConnection } from "./api/client";

export interface RemoteDataPlane {
  org: { id: string; name: string; role: string };
  data_plane: { id: string; name: string; region: string; status: string; address: string | null };
}

const CONTROL_KEY = "quark.control";

export function remoteAvailable(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

async function invoke<T>(cmd: string, args: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(cmd, args);
}

/** Lets requests to a remote data plane get their tokens from the shell. Call once at start. */
export function initRemote() {
  if (!remoteAvailable()) return;
  setTokenSource((conn: RemoteConnection, fresh: boolean) =>
    invoke<DataPlaneToken>("remote_token", { control: conn.control, dataPlane: conn.dataPlane, fresh }));
  setDeviceTokenSource((address) => invoke<string | null>("pairing_token", { address }));
  watchSigninChanges();
}

/** What the shell says when a sign-in or pairing began, ended or was replaced. */
export interface SigninChanged { kind: string; control?: string | null; address?: string | null; source?: string | null }

/** Whether a sign-in change concerns the connection this window shows. */
export function signinChangeConcerns(p: SigninChanged, here: { control: string | null; daemon: string }): boolean {
  if (p.kind === "cloud") return sameAddress(p.control, here.control);
  if (p.kind === "pairing") return !here.control && sameAddress(p.address, here.daemon);
  return false;
}

/**
 * A sign-in changed somewhere on this computer. Every window drops the cached
 * device token for a pairing change, whichever connection it shows: the next
 * request asks the shell again, so a token read before the change is not sent.
 * A window whose connection it concerns then starts afresh; the window that
 * did it (named in `source`) starts itself through its own caller, exactly once.
 */
export function handleSigninChanged(p: SigninChanged): void {
  if (p.kind === "pairing" && p.address) forgetDeviceToken(p.address);
  if (p.source && p.source === windowLabel()) return;
  if (!signinChangeConcerns(p, { control: remoteConnection()?.control ?? null, daemon: daemonUrl() })) return;
  void import("./store").then(({ start }) => { void start(); });
}

export function watchSigninChanges(): void {
  if (!remoteAvailable()) return;
  void import("@tauri-apps/api/event")
    .then(({ listen }) => listen<SigninChanged>("signin-changed", (e) => handleSigninChanged(e.payload)))
    .catch(() => { /* no events: the window keeps its sign-in until it asks again */ });
}

/** Signs this computer in to the Quark at `address` with a code; the shell keeps the sign-in. */
export async function pairWithCode(address: string, code: string): Promise<void> {
  if (!remoteAvailable()) throw new Error("Open that address in this browser to sign in to it.");
  await invoke<string>("pairing_pair", { address, code });
  forgetDeviceToken(address);
}

/** Ends this computer's sign-in to the Quark at `address`, if it has one. */
export async function endPairing(address: string): Promise<void> {
  if (!remoteAvailable()) return;
  await invoke("pairing_sign_out", { address });
  forgetDeviceToken(address);
}

/** The control plane last signed in to, for the sign-in form. */
export function lastControl(): string {
  try { return localStorage.getItem(CONTROL_KEY) ?? ""; } catch { return ""; }
}

/** Signs in through the browser; resolves once the browser comes back. */
export async function signIn(control: string): Promise<{ user: { login?: string | null; name: string } }> {
  const me = await invoke<{ user: { login?: string | null; name: string } }>("remote_sign_in", { control });
  try { localStorage.setItem(CONTROL_KEY, control.trim()); } catch { /* storage unavailable */ }
  return me;
}

export function dataPlanes(control: string): Promise<RemoteDataPlane[]> {
  return invoke<RemoteDataPlane[]>("remote_data_planes", { control });
}

/** Who is signed in to a Quark Cloud from this computer; refused when nobody is. */
export function cloudMe(control: string): Promise<{ user: { login?: string | null; name: string } }> {
  return invoke("remote_me", { control });
}

/** Signs this computer out of a Quark Cloud, for every connection through it. */
export function signOut(control: string): Promise<void> {
  return invoke("remote_sign_out", { control });
}

export interface GitHubInstallation { id: number; account: string; kind?: string }

/** An org's GitHub link: the App installation its cores clone and push with. */
export interface OrgGitHub {
  ready: boolean;
  install_url?: string | null;
  installation: GitHubInstallation | null;
  /** For an admin: installations on their own account or an organization they own. */
  linkable: GitHubInstallation[];
}

export function orgGitHub(control: string, org: string): Promise<OrgGitHub> {
  return invoke<OrgGitHub>("remote_org_github", { control, org });
}

export function linkGitHub(control: string, org: string, installation: number): Promise<unknown> {
  return invoke("remote_link_github", { control, org, installation });
}

/** A device asking to sign in with a code: its name, shown before approving. */
export function deviceLookup(control: string, userCode: string): Promise<{ device: string; expires_in: number }> {
  return invoke("remote_device_lookup", { control, userCode });
}

/** Signs the device waiting on `userCode` in as the person signed in here. */
export function deviceApprove(control: string, userCode: string): Promise<{ device: string }> {
  return invoke("remote_device_approve", { control, userCode });
}

/** A device sign-in code that arrived by link (`quark://device?control=…&code=…`). */
export interface DeviceCodeLink { control: string; code: string }
export const DEVICE_CODE_EVENT = "quark:device-code";
/** A code for a Quark at its own address, by link (`quark://pair?address=…&code=…`). */
export interface PairLink { address: string; code: string }
export const PAIR_EVENT = "quark:pair-code";
