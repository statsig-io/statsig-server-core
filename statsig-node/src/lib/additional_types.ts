import { SecondaryExposure } from './statsig-generated';

export type StickyValues = {
  value: boolean;
  json_value: Record<string, unknown>;
  rule_id: string;
  group_name: string | null;
  secondary_exposures: SecondaryExposure[];
  undelegated_secondary_exposures: SecondaryExposure[];
  config_delegate: string | null;
  explicit_parameters: string[] | null;
  time: number;
  configVersion?: number | undefined;
};

export type UserPersistedValues = Record<string, StickyValues>;

export type SdkEvent =
  | '*'
  | 'gate_evaluated'
  | 'dynamic_config_evaluated'
  | 'experiment_evaluated'
  | 'layer_evaluated'
  | 'specs_updated';

/** Experimental POC projection; never contains SDK credentials or private user attributes. */
export type ExposureRecord = {
  version: 1;
  deliveryId: string;
  time: number;
  kind: 'gate' | 'config' | 'experiment' | 'layer_parameter' | 'secondary' | 'event';
  name: string;
  ruleID?: string;
  identity: { userID?: string; customIDs?: Record<string, string> };
  idType?: string;
  groupName?: string;
  groupID?: string;
  parameterName?: string;
  allocatedExperiment?: string;
  isExplicitParameter?: boolean;
  value?: unknown;
  eventName?: string;
  metadata?: Record<string, unknown>;
  secondaryExposures?: SecondaryExposure[];
};

export type ExposureFlushResult = {
  watermark: number; accepted: number; pending: number;
  terminalUnaccepted: number; deadlineExpired: boolean;
};
export type ExposureDeliveryStats = {
  admitted: number; accepted: number; attempts: number; retryAttempts: number;
  overflowDrops: number; terminalUnaccepted: number; timeouts: number;
  /** Available on Core versions with bounded callback recovery. */
  sealedDrops?: number;
  lateCompletions: number; lateAccepted: number;
  pendingCount: number; pendingBytes: number; inFlightCount: number; inFlightBytes: number;
};

type HttpLaneStats = {
  admitted: number; accepted: number; terminalUnaccepted: number;
  overflowDrops: number; retainedCount: number; retainedBytes: number;
};

export type DeliveryQueueStats = {
  diagnostics: HttpLaneStats;
  shared: { retainedCount: number; retainedBytes: number; maxCount: number; maxBytes: number };
  http: {
    attempts: number; combinedBatches: number; diagnosticBatches: number;
    standardBatches: number; failures: number; acceptedStandard: number; acceptedDiagnostics: number;
  };
} & (
  | { mode: 'default'; standard: HttpLaneStats }
  | { mode: 'byo'; standard: ExposureDeliveryStats }
);
