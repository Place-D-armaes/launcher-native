//! The question a launch answers before a client process exists.
//!
//! `InstanceService` holds the launch reservation and asks one thing of whoever
//! wired itself in: is this instance safe to start? A `GateRefusal` is the answer
//! in the negative, with the reason a host can show. The trait lives inside
//! `instance::launch`, so the shape of the question belongs to the launcher core
//! and an outside subsystem supplies the judgement — `build::service` refuses a
//! client directory its last pass did not reconcile, and `instance` never names
//! `build` to learn that.
//!
//! The gate is consulted with the reservation already held, so a refusal is
//! `InstanceError::LaunchRefused` on an instance that exists and is otherwise
//! launchable. It must fail closed: an implementation that cannot reach its
//! evidence refuses.

use async_trait::async_trait;

use crate::instance::model::InstanceId;

/// Why a launch is not safe, in the words a host presents.
#[derive(Debug, Clone)]
pub(crate) struct GateRefusal {
    pub reason: String,
}

/// Judgement asked of an instance before its command is assembled.
#[async_trait]
pub(crate) trait LaunchGate: Send + Sync {
    async fn allow(&self, instance: InstanceId) -> Option<GateRefusal>;
}

/// The gate of a launcher that manages no builds: every launch it is asked about
/// is one it has no evidence against. This is what `InstanceService` holds when
/// no build service is wired, so the gate adds nothing to an ordinary instance.
#[derive(Debug, Clone, Default)]
pub(crate) struct AllowAllGate;

#[async_trait]
impl LaunchGate for AllowAllGate {
    async fn allow(&self, _instance: InstanceId) -> Option<GateRefusal> {
        None
    }
}
