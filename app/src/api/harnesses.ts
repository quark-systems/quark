// Agent harnesses and agent config validation.

import { req } from "./client";
import { AgentConfig } from "./projects";

export type Effort = "low" | "medium" | "high" | "xhigh" | "max";
export type AgentRole = "coordinator" | "worker";
export interface HarnessInfo {
  id: string; name: string; roles: AgentRole[];
  install: { installed: boolean; version?: string | null; path?: string | null; install_hint: string };
  models: { selection: "free_form" | "provider_qualified" | "automatic"; discovery?: string | null };
  efforts: Effort[];
  auth: HarnessAuth;
  transcript: boolean;
  /** Variable that selects an account's config directory; null when the harness has only its default account. */
  account_env?: string | null;
  /** Variable that signs the harness in with an API key, when its extra accounts are keys (IBM Bob). */
  key_env?: string | null;
  /** Variable its workers on worker hosts sign in with, from the account's host token (Claude Code: CLAUDE_CODE_OAUTH_TOKEN). */
  host_token_env?: string | null;
  /** The command that makes a host token, e.g. `claude setup-token`. */
  host_token_command?: string | null;
}
/** `GET /v1/harnesses/{id}/models`: what a model picker offers. */
export interface HarnessModelList {
  harness: string;
  selection: HarnessInfo["models"]["selection"];
  /** `accounts`: the enabled accounts (labels) whose catalog lists it, when accounts differ. */
  models: { id: string; source: "catalog" | "known"; default?: boolean; accounts?: string[] }[];
  /** Why the harness's own catalog could not be read (an account's label first). */
  error?: string | null;
}
export type AuthState = "configured" | "not_configured" | "unknown";
export interface HarnessAuth { state: AuthState; detail?: string | null }
export interface ValidationIssue { field: string; code: string; message: string }
export interface HarnessValidation { valid: boolean; errors: ValidationIssue[]; warnings: ValidationIssue[] }

export const harnessesApi = {
  harnesses: () => req<HarnessInfo[]>("GET", "/v1/harnesses"),
  harnessModels: (id: string) => req<HarnessModelList>("GET", `/v1/harnesses/${encodeURIComponent(id)}/models`),
  validateAgent: (config: AgentConfig, role: AgentRole) =>
    req<HarnessValidation>("POST", "/v1/harnesses:validate", { config, role }),
};
