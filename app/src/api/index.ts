// Typed client for the quarkd v1 API. Shapes follow api/openapi.json and the Phase 1 PRs
// listed in app/CONTRACT.md.
//
// One module per domain; a new domain adds a file, an export line and its
// spread into `api` here.

export * from "./client";
export * from "./attribution";
export * from "./agents";
export * from "./projects";
export * from "./splits";
export * from "./transfers";
export * from "./tasks";
export * from "./decisions";
export * from "./memory";
export * from "./artifacts";
export * from "./harnesses";
export * from "./accounts";
export * from "./transcripts";
export * from "./terminals";
export * from "./dispatch";
export * from "./pullRequests";
export * from "./settings";
export * from "./metrics";
export * from "./automation";
export * from "./overview";
export * from "./personas";
export * from "./hosts";
export * from "./beads";
export * from "./collections";
export * from "./preferences";
export * from "./telemetry";
export * from "./imports";
export * from "./setup";
export * from "./update";
export * from "./activity";
export * from "./sideChats";
export * from "./systemHealth";
export * from "./pairing";
export * from "./audit";
export * from "./webSearch";

import { agentsApi } from "./agents";
import { projectsApi } from "./projects";
import { splitsApi } from "./splits";
import { transfersApi } from "./transfers";
import { tasksApi } from "./tasks";
import { decisionsApi } from "./decisions";
import { memoryApi } from "./memory";
import { artifactsApi } from "./artifacts";
import { harnessesApi } from "./harnesses";
import { accountsApi } from "./accounts";
import { transcriptsApi } from "./transcripts";
import { terminalsApi } from "./terminals";
import { dispatchApi } from "./dispatch";
import { pullRequestsApi } from "./pullRequests";
import { settingsApi } from "./settings";
import { metricsApi } from "./metrics";
import { automationApi } from "./automation";
import { overviewApi } from "./overview";
import { personasApi } from "./personas";
import { hostsApi } from "./hosts";
import { beadsApi } from "./beads";
import { collectionsApi } from "./collections";
import { preferencesApi } from "./preferences";
import { telemetryApi } from "./telemetry";
import { importsApi } from "./imports";
import { setupApi } from "./setup";
import { updateApi } from "./update";
import { activityApi } from "./activity";
import { sideChatsApi } from "./sideChats";
import { systemHealthApi } from "./systemHealth";
import { pairingApi } from "./pairing";
import { auditApi } from "./audit";
import { webSearchApi } from "./webSearch";

export const api = {
  ...agentsApi,
  ...projectsApi,
  ...splitsApi,
  ...transfersApi,
  ...tasksApi,
  ...decisionsApi,
  ...memoryApi,
  ...artifactsApi,
  ...harnessesApi,
  ...accountsApi,
  ...transcriptsApi,
  ...terminalsApi,
  ...dispatchApi,
  ...pullRequestsApi,
  ...settingsApi,
  ...metricsApi,
  ...automationApi,
  ...overviewApi,
  ...personasApi,
  ...hostsApi,
  ...beadsApi,
  ...collectionsApi,
  ...preferencesApi,
  ...telemetryApi,
  ...importsApi,
  ...setupApi,
  ...updateApi,
  ...activityApi,
  ...sideChatsApi,
  ...systemHealthApi,
  ...pairingApi,
  ...auditApi,
  ...webSearchApi,
};
