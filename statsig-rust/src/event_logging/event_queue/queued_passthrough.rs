use crate::event_logging::{
    exposure_sampling::EvtSamplingDecision, statsig_event_internal::StatsigEventInternal,
};

use super::{
    queued_event::{EnqueueOperation, QueuedEvent, QueuedExposure},
    queued_gate_expo::EnqueueGateExpoOp,
};

pub struct EnqueuePassthroughOp {
    pub event: StatsigEventInternal,
}

impl EnqueueOperation for EnqueuePassthroughOp {
    fn as_exposure(&self) -> Option<&impl QueuedExposure<'_>> {
        None::<&EnqueueGateExpoOp>
    }

    fn into_queued_event(self, _sampling_decision: EvtSamplingDecision) -> QueuedEvent {
        QueuedEvent::Passthrough(self.event)
    }
}

// Separate internal provenance; custom event names never select the diagnostic route.
pub struct EnqueueDiagnosticOp {
    pub event: StatsigEventInternal,
}
impl EnqueueOperation for EnqueueDiagnosticOp {
    fn is_sdk_diagnostic(&self) -> bool {
        true
    }
    fn as_exposure(&self) -> Option<&impl QueuedExposure<'_>> {
        None::<&EnqueueGateExpoOp>
    }
    fn into_queued_event(self, _: EvtSamplingDecision) -> QueuedEvent {
        QueuedEvent::Passthrough(self.event)
    }
}
