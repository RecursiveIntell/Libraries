use std::collections::{BTreeMap, BTreeSet};

use agent_graph::consumer_bridge::{
    acknowledge_execution_consumption, project_execution_fact_for_application, ApplicationGrantV1,
    ConsumerAcknowledgementRequestV1, ConsumerBridgeError, ConsumerRequestV1, ExecutionFactV1,
    InMemoryConsumerOwners,
};

#[test]
fn app_01_two_apps_share_execution_fact_without_domain_truth_or_memory_leakage() {
    let fact = ExecutionFactV1 {
        fact_id: "fact:run-1".into(),
        run_id: "run-1".into(),
        receipt_digest: "sha256:receipt".into(),
        artifact_refs: vec!["artifact:one".into()],
    };
    let mut owners = InMemoryConsumerOwners {
        facts: BTreeMap::from([(fact.fact_id.clone(), fact.clone())]),
        grants: BTreeMap::new(),
        accepted_outputs: BTreeMap::new(),
        ..InMemoryConsumerOwners::default()
    };
    owners.grants.insert(
        "app:audit".into(),
        ApplicationGrantV1 {
            app_id: "app:audit".into(),
            memory_namespace: "memory:audit".into(),
            permitted_fact_ids: BTreeSet::from([fact.fact_id.clone()]),
            output_policy_id: "policy:audit".into(),
            purpose: "audit".into(),
        },
    );
    owners.grants.insert(
        "app:report".into(),
        ApplicationGrantV1 {
            app_id: "app:report".into(),
            memory_namespace: "memory:report".into(),
            permitted_fact_ids: BTreeSet::from([fact.fact_id.clone()]),
            output_policy_id: "policy:report".into(),
            purpose: "report".into(),
        },
    );
    owners.accepted_outputs.insert(
        "app:audit:policy:audit".into(),
        BTreeSet::from(["audit-domain-ok".into()]),
    );
    owners.accepted_outputs.insert(
        "app:report:policy:report".into(),
        BTreeSet::from(["report-domain-ok".into()]),
    );

    let audit = project_execution_fact_for_application(
        &ConsumerRequestV1 {
            app_id: "app:audit".into(),
            fact_id: fact.fact_id.clone(),
            memory_namespace: "memory:audit".into(),
            domain_output: "audit-domain-ok".into(),
            ui_cached_fact: Some(fact.clone()),
        },
        &owners,
    )
    .unwrap();
    let report = project_execution_fact_for_application(
        &ConsumerRequestV1 {
            app_id: "app:report".into(),
            fact_id: fact.fact_id.clone(),
            memory_namespace: "memory:report".into(),
            domain_output: "report-domain-ok".into(),
            ui_cached_fact: Some(fact.clone()),
        },
        &owners,
    )
    .unwrap();

    assert_eq!(audit.execution_fact_id, report.execution_fact_id);
    assert_eq!(audit.receipt_digest, report.receipt_digest);
    assert_ne!(audit.output_policy_id, report.output_policy_id);
    assert_ne!(audit.domain_output, report.domain_output);
    assert_ne!(audit.memory_namespace, report.memory_namespace);
    assert!(!audit.memory_content_included && !report.memory_content_included);
    assert!(!audit.canonical_fact_created && !report.canonical_fact_created);
    assert_eq!(
        owners.facts.len(),
        1,
        "UI projections duplicated canonical facts"
    );

    let cross_app = project_execution_fact_for_application(
        &ConsumerRequestV1 {
            app_id: "app:audit".into(),
            fact_id: fact.fact_id.clone(),
            memory_namespace: "memory:report".into(),
            domain_output: "audit-domain-ok".into(),
            ui_cached_fact: None,
        },
        &owners,
    );
    assert_eq!(cross_app, Err(ConsumerBridgeError::MemoryNamespaceMismatch));

    let wrong_domain = project_execution_fact_for_application(
        &ConsumerRequestV1 {
            app_id: "app:report".into(),
            fact_id: fact.fact_id.clone(),
            memory_namespace: "memory:report".into(),
            domain_output: "audit-domain-ok".into(),
            ui_cached_fact: None,
        },
        &owners,
    );
    assert_eq!(wrong_domain, Err(ConsumerBridgeError::DomainOutputRejected));

    let mut forged = fact;
    forged.receipt_digest = "sha256:forged".into();
    let ui_conflict = project_execution_fact_for_application(
        &ConsumerRequestV1 {
            app_id: "app:audit".into(),
            fact_id: "fact:run-1".into(),
            memory_namespace: "memory:audit".into(),
            domain_output: "audit-domain-ok".into(),
            ui_cached_fact: Some(forged),
        },
        &owners,
    );
    assert_eq!(ui_conflict, Err(ConsumerBridgeError::ConflictingUiFact));
    assert_eq!(owners.facts.len(), 1);
}

#[test]
fn pr11_owner_fact_must_match_permitted_identity() {
    let owner = InMemoryConsumerOwners {
        facts: BTreeMap::from([(
            "allowed".into(),
            ExecutionFactV1 {
                fact_id: "different".into(),
                run_id: "secret".into(),
                receipt_digest: "secret".into(),
                artifact_refs: vec![],
            },
        )]),
        grants: BTreeMap::from([(
            "app".into(),
            ApplicationGrantV1 {
                app_id: "app".into(),
                memory_namespace: "ns".into(),
                permitted_fact_ids: BTreeSet::from(["allowed".into()]),
                output_policy_id: "policy".into(),
                purpose: "test".into(),
            },
        )]),
        accepted_outputs: BTreeMap::new(),
        ..InMemoryConsumerOwners::default()
    };
    let result = project_execution_fact_for_application(
        &ConsumerRequestV1 {
            app_id: "app".into(),
            fact_id: "allowed".into(),
            memory_namespace: "ns".into(),
            domain_output: "".into(),
            ui_cached_fact: None,
        },
        &owner,
    );
    assert_eq!(result, Err(ConsumerBridgeError::FactIdentityMismatch));
}

fn acknowledgement_request() -> ConsumerAcknowledgementRequestV1 {
    ConsumerAcknowledgementRequestV1 {
        app_id: "app:consumer".into(),
        fact_id: "fact:run-1".into(),
        authority_generation: 7,
        delivered_artifact_ref: "artifact:one".into(),
        consumer_operation_id: "operation:plan-accept".into(),
        committed_result_ref: "result:plan-1".into(),
        outcome: "accepted".into(),
    }
}

fn acknowledgement_owner() -> InMemoryConsumerOwners {
    let fact = ExecutionFactV1 {
        fact_id: "fact:run-1".into(),
        run_id: "run-1".into(),
        receipt_digest: "sha256:receipt".into(),
        artifact_refs: vec!["artifact:one".into()],
    };
    InMemoryConsumerOwners {
        facts: BTreeMap::from([(fact.fact_id.clone(), fact)]),
        grants: BTreeMap::from([(
            "app:consumer".into(),
            ApplicationGrantV1 {
                app_id: "app:consumer".into(),
                memory_namespace: "memory:consumer".into(),
                permitted_fact_ids: BTreeSet::from(["fact:run-1".into()]),
                output_policy_id: "policy:consumer".into(),
                purpose: "plan-acceptance".into(),
            },
        )]),
        committed_results: BTreeSet::from([("app:consumer".into(), "result:plan-1".into())]),
        authority_generations: BTreeMap::from([("app:consumer".into(), 7)]),
        ..InMemoryConsumerOwners::default()
    }
}

#[test]
fn consumer_ack_requires_owner_readback_and_exact_delivered_artifact() {
    let mut owners = acknowledgement_owner();
    let request = acknowledgement_request();

    let acknowledged = acknowledge_execution_consumption(&request, &mut owners).unwrap();
    assert_eq!(acknowledged.app_id, request.app_id);
    assert_eq!(acknowledged.fact_id, request.fact_id);
    assert_eq!(
        acknowledged.delivered_artifact_ref,
        request.delivered_artifact_ref
    );
    assert_eq!(
        acknowledged.consumer_operation_id,
        request.consumer_operation_id
    );
    assert_eq!(
        acknowledged.committed_result_ref,
        request.committed_result_ref
    );
    assert_eq!(acknowledged.outcome, "accepted");
    assert_eq!(owners.acknowledgements.len(), 1);

    let duplicate = acknowledge_execution_consumption(&request, &mut owners).unwrap();
    assert_eq!(duplicate, acknowledged);
    assert_eq!(owners.acknowledgements.len(), 1, "retry double-counted use");

    let mut conflicting = request.clone();
    conflicting.outcome = "rejected".into();
    assert_eq!(
        acknowledge_execution_consumption(&conflicting, &mut owners),
        Err(ConsumerBridgeError::ConflictingAcknowledgement)
    );
    assert_eq!(owners.acknowledgements.len(), 1, "conflict overwrote use");

    let mut wrong_artifact = request;
    wrong_artifact.delivered_artifact_ref = "artifact:not-delivered".into();
    assert_eq!(
        acknowledge_execution_consumption(&wrong_artifact, &mut owners),
        Err(ConsumerBridgeError::ArtifactNotDelivered)
    );
    assert_eq!(owners.acknowledgements.len(), 1);
}

#[test]
fn consumer_ack_rejects_missing_result_readback_and_unpermitted_consumer() {
    let mut owners = acknowledgement_owner();
    owners.committed_results.clear();
    assert_eq!(
        acknowledge_execution_consumption(&acknowledgement_request(), &mut owners),
        Err(ConsumerBridgeError::CommittedResultUnverified)
    );
    assert!(owners.acknowledgements.is_empty());

    let mut request = acknowledgement_request();
    request.app_id = "app:other".into();
    assert_eq!(
        acknowledge_execution_consumption(&request, &mut owners),
        Err(ConsumerBridgeError::AcknowledgementNotPermitted)
    );
    assert!(owners.acknowledgements.is_empty());
}

#[test]
fn consumer_ack_rejects_stale_generation_and_incomplete_commit() {
    let mut owners = acknowledgement_owner();
    let mut stale = acknowledgement_request();
    stale.authority_generation = 8;
    assert_eq!(
        acknowledge_execution_consumption(&stale, &mut owners),
        Err(ConsumerBridgeError::StaleAuthorityGeneration)
    );
    assert!(owners.acknowledgements.is_empty());

    let mut incomplete = acknowledgement_request();
    incomplete.consumer_operation_id.clear();
    assert_eq!(
        acknowledge_execution_consumption(&incomplete, &mut owners),
        Err(ConsumerBridgeError::CommittedResultUnverified)
    );
    assert!(owners.acknowledgements.is_empty());
}
