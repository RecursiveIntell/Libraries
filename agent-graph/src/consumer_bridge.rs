use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionFactV1 {
    pub fact_id: String,
    pub run_id: String,
    pub receipt_digest: String,
    pub artifact_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationGrantV1 {
    pub app_id: String,
    pub memory_namespace: String,
    pub permitted_fact_ids: BTreeSet<String>,
    pub output_policy_id: String,
    pub purpose: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerRequestV1 {
    pub app_id: String,
    pub fact_id: String,
    pub memory_namespace: String,
    pub domain_output: String,
    pub ui_cached_fact: Option<ExecutionFactV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumerProjectionV1 {
    pub app_id: String,
    pub execution_fact_id: String,
    pub run_id: String,
    pub receipt_digest: String,
    pub artifact_refs: Vec<String>,
    pub output_policy_id: String,
    pub domain_output: String,
    pub memory_namespace: String,
    pub memory_content_included: bool,
    pub canonical_fact_created: bool,
}

/// Owner-verified proof that a consuming operation committed a result from
/// the exact artifact version delivered by the execution owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumerAcknowledgementV1 {
    pub app_id: String,
    pub fact_id: String,
    pub authority_generation: u64,
    pub delivered_artifact_ref: String,
    pub consumer_operation_id: String,
    pub committed_result_ref: String,
    pub outcome: String,
}

/// References presented at the consuming owner's commit boundary. This is
/// not authority: the owner must authenticate the caller and read back the
/// committed result before acknowledging consumption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerAcknowledgementRequestV1 {
    pub app_id: String,
    pub fact_id: String,
    pub authority_generation: u64,
    pub delivered_artifact_ref: String,
    pub consumer_operation_id: String,
    pub committed_result_ref: String,
    pub outcome: String,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConsumerBridgeError {
    #[error("application grant does not match caller")]
    GrantMismatch,
    #[error("memory namespace does not match the application grant")]
    MemoryNamespaceMismatch,
    #[error("execution fact is not admitted for this application")]
    FactNotPermitted,
    #[error("canonical execution fact is unavailable")]
    FactUnavailable,
    #[error("canonical execution fact identity does not match permitted request")]
    FactIdentityMismatch,
    #[error("domain output check failed")]
    DomainOutputRejected,
    #[error("UI/cache supplied a conflicting canonical fact")]
    ConflictingUiFact,
    #[error("execution fact is not available to the current consumer")]
    AcknowledgementNotPermitted,
    #[error("acknowledged artifact is not part of the delivered execution fact")]
    ArtifactNotDelivered,
    #[error("consumer owner did not confirm committed-result readback")]
    CommittedResultUnverified,
    #[error("consumer owner has a conflicting acknowledgement for this fact")]
    ConflictingAcknowledgement,
    #[error("consumer authority generation is stale or unavailable")]
    StaleAuthorityGeneration,
}

pub trait ConsumerOwnerPort: Send + Sync {
    fn current_grant(&self, app_id: &str) -> Option<ApplicationGrantV1>;
    fn current_authority_generation(&self, app_id: &str) -> Option<u64>;
    fn execution_fact(&self, fact_id: &str) -> Option<ExecutionFactV1>;
    fn validate_domain_output(&self, app_id: &str, output_policy_id: &str, output: &str) -> bool;
    /// Persist idempotently only after ordinary durable result readback.
    fn commit_consumption_acknowledgement(
        &mut self,
        acknowledgement: ConsumerAcknowledgementV1,
    ) -> Result<ConsumerAcknowledgementV1, ConsumerBridgeError>;
    fn committed_result_readback(&self, app_id: &str, result_ref: &str) -> bool;
}

/// Record consumption only at the consuming owner's commit boundary.
/// Projection or delivery by itself never calls this and never counts as use.
pub fn acknowledge_execution_consumption(
    request: &ConsumerAcknowledgementRequestV1,
    owner: &mut dyn ConsumerOwnerPort,
) -> Result<ConsumerAcknowledgementV1, ConsumerBridgeError> {
    let grant = owner
        .current_grant(&request.app_id)
        .ok_or(ConsumerBridgeError::AcknowledgementNotPermitted)?;
    if grant.app_id != request.app_id || !grant.permitted_fact_ids.contains(&request.fact_id) {
        return Err(ConsumerBridgeError::AcknowledgementNotPermitted);
    }
    if owner.current_authority_generation(&request.app_id) != Some(request.authority_generation) {
        return Err(ConsumerBridgeError::StaleAuthorityGeneration);
    }
    let fact = owner
        .execution_fact(&request.fact_id)
        .ok_or(ConsumerBridgeError::FactUnavailable)?;
    if fact.fact_id != request.fact_id {
        return Err(ConsumerBridgeError::FactIdentityMismatch);
    }
    if !fact
        .artifact_refs
        .iter()
        .any(|artifact| artifact == &request.delivered_artifact_ref)
    {
        return Err(ConsumerBridgeError::ArtifactNotDelivered);
    }
    if request.consumer_operation_id.is_empty()
        || request.committed_result_ref.is_empty()
        || request.outcome.is_empty()
    {
        return Err(ConsumerBridgeError::CommittedResultUnverified);
    }
    if !owner.committed_result_readback(&request.app_id, &request.committed_result_ref) {
        return Err(ConsumerBridgeError::CommittedResultUnverified);
    }
    owner.commit_consumption_acknowledgement(ConsumerAcknowledgementV1 {
        app_id: request.app_id.clone(),
        fact_id: request.fact_id.clone(),
        authority_generation: request.authority_generation,
        delivered_artifact_ref: request.delivered_artifact_ref.clone(),
        consumer_operation_id: request.consumer_operation_id.clone(),
        committed_result_ref: request.committed_result_ref.clone(),
        outcome: request.outcome.clone(),
    })
}

pub fn project_execution_fact_for_application(
    request: &ConsumerRequestV1,
    owner: &dyn ConsumerOwnerPort,
) -> Result<ConsumerProjectionV1, ConsumerBridgeError> {
    let grant = owner
        .current_grant(&request.app_id)
        .ok_or(ConsumerBridgeError::GrantMismatch)?;
    if grant.app_id != request.app_id {
        return Err(ConsumerBridgeError::GrantMismatch);
    }
    if grant.memory_namespace != request.memory_namespace {
        return Err(ConsumerBridgeError::MemoryNamespaceMismatch);
    }
    if !grant.permitted_fact_ids.contains(&request.fact_id) {
        return Err(ConsumerBridgeError::FactNotPermitted);
    }
    let fact = owner
        .execution_fact(&request.fact_id)
        .ok_or(ConsumerBridgeError::FactUnavailable)?;
    if fact.fact_id != request.fact_id {
        return Err(ConsumerBridgeError::FactIdentityMismatch);
    }
    if let Some(cached) = &request.ui_cached_fact {
        if cached != &fact {
            return Err(ConsumerBridgeError::ConflictingUiFact);
        }
    }
    if !owner.validate_domain_output(
        &request.app_id,
        &grant.output_policy_id,
        &request.domain_output,
    ) {
        return Err(ConsumerBridgeError::DomainOutputRejected);
    }
    Ok(ConsumerProjectionV1 {
        app_id: request.app_id.clone(),
        execution_fact_id: fact.fact_id,
        run_id: fact.run_id,
        receipt_digest: fact.receipt_digest,
        artifact_refs: fact.artifact_refs,
        output_policy_id: grant.output_policy_id,
        domain_output: request.domain_output.clone(),
        memory_namespace: grant.memory_namespace,
        memory_content_included: false,
        canonical_fact_created: false,
    })
}

#[derive(Default)]
pub struct InMemoryConsumerOwners {
    pub facts: BTreeMap<String, ExecutionFactV1>,
    pub grants: BTreeMap<String, ApplicationGrantV1>,
    pub accepted_outputs: BTreeMap<String, BTreeSet<String>>,
    pub acknowledgements: BTreeMap<(String, String), ConsumerAcknowledgementV1>,
    pub committed_results: BTreeSet<(String, String)>,
    pub authority_generations: BTreeMap<String, u64>,
}

impl ConsumerOwnerPort for InMemoryConsumerOwners {
    fn current_grant(&self, app_id: &str) -> Option<ApplicationGrantV1> {
        self.grants.get(app_id).cloned()
    }

    fn current_authority_generation(&self, app_id: &str) -> Option<u64> {
        self.authority_generations.get(app_id).copied()
    }

    fn execution_fact(&self, fact_id: &str) -> Option<ExecutionFactV1> {
        self.facts.get(fact_id).cloned()
    }

    fn validate_domain_output(&self, app_id: &str, output_policy_id: &str, output: &str) -> bool {
        self.accepted_outputs
            .get(&format!("{app_id}:{output_policy_id}"))
            .is_some_and(|accepted| accepted.contains(output))
    }

    fn commit_consumption_acknowledgement(
        &mut self,
        acknowledgement: ConsumerAcknowledgementV1,
    ) -> Result<ConsumerAcknowledgementV1, ConsumerBridgeError> {
        let key = (
            acknowledgement.app_id.clone(),
            acknowledgement.fact_id.clone(),
        );
        if let Some(existing) = self.acknowledgements.get(&key) {
            return if existing == &acknowledgement {
                Ok(existing.clone())
            } else {
                Err(ConsumerBridgeError::ConflictingAcknowledgement)
            };
        }
        self.acknowledgements.insert(key, acknowledgement.clone());
        Ok(acknowledgement)
    }

    fn committed_result_readback(&self, app_id: &str, result_ref: &str) -> bool {
        self.committed_results
            .contains(&(app_id.to_owned(), result_ref.to_owned()))
    }
}
