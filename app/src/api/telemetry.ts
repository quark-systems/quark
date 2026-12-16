// Telemetry: off until the person chooses a level (docs/configuration/telemetry.md). quarkd keeps
// the choice, so the app, QuarkBar and the CLI share one switch.

import { req } from "./client";

/** How much is shared. `usage`: product events and AI usage metadata, no content. `content`: adds
 * prompts, outputs, tool input and output, and unmasked screens. */
export type TelemetryLevel = "off" | "usage" | "content";

/** Why the level in effect differs from the one chosen. */
export type TelemetryLimit = "do_not_track" | "environment" | "org" | "no_key";

export interface TelemetryStatus {
  level: TelemetryLevel;
  effective: TelemetryLevel;
  limit: TelemetryLimit | null;
  host: string;
  install_id: string;
  /** The PostHog key Quark Cloud was deployed with, on a Cloud runtime. */
  key?: string | null;
}

export interface TelemetryEvent {
  event: string;
  at: string;
  properties: Record<string, unknown>;
  sent: boolean;
}

export const telemetryApi = {
  telemetry: () => req<TelemetryStatus>("GET", "/v1/telemetry"),
  setTelemetry: (level: TelemetryLevel) => req<TelemetryStatus>("PATCH", "/v1/telemetry", { level }),
  recentTelemetry: (limit = 50) => req<TelemetryEvent[]>("GET", `/v1/telemetry/recent?limit=${limit}`),
};
