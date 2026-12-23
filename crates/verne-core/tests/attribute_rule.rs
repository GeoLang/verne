use verne_core::{
    ClassRead, EsriAttributeRule, JudgedAttributeRule, NewRelationship, Outcome,
    judge_attribute_rule,
};

fn relationship(name: &str, origin: &str, destination: &str) -> NewRelationship {
    NewRelationship {
        name: name.into(),
        origin_dataset: origin.into(),
        destination_dataset: destination.into(),
        origin_primary_key: "id".into(),
        origin_foreign_key: "parent".into(),
        mapping: None,
        cardinality: "one_to_many".into(),
        forward_label: String::new(),
        backward_label: String::new(),
        is_composite: false,
    }
}

fn judge(script: &str) -> JudgedAttributeRule {
    let rule = EsriAttributeRule {
        name: "related".into(),
        rule_type: "esriARTCalculation".into(),
        triggering_events: vec!["esriARTEUpdate".into()],
        triggering_fields: Vec::new(),
        evaluation_order: 1,
        field_name: Some("depth".into()),
        subtype_code: -1,
        subtype_codes: Vec::new(),
        description: None,
        error_number: -1,
        error_message: None,
        severity: -1,
        user_editable: true,
        is_enabled: true,
        references_external_service: false,
        exclude_from_client_evaluation: false,
        script_expression: script.into(),
        has_check_parameters: false,
        category: None,
        tags: None,
        batch: false,
    };
    let created = [
        relationship("wells_logs", "wells", "logs"),
        relationship("logs_samples", "logs", "samples"),
        relationship("pads_roads", "pads", "roads"),
    ];
    judge_attribute_rule(
        "wells",
        "related",
        Ok(rule),
        &created,
        |class| match class {
            "wells" => Some(ClassRead::OwnClass),
            "pads" => Some(ClassRead::OtherClass("pads".into())),
            _ => None,
        },
    )
}

#[test]
fn a_rule_is_carried_when_the_load_creates_the_relationships_it_reads() {
    for (script, names) in [
        (
            "Count(FeatureSetByRelationshipName($feature, 'wells_logs'))",
            "wells_logs",
        ),
        (
            "var log = First(FeatureSetByRelationshipName($feature, 'wells_logs'));
             Count(FeatureSetByRelationshipName(log, 'logs_samples'))",
            "wells_logs, logs_samples",
        ),
        (
            "var pad = First(FeatureSetByName($datastore, 'pads'));
             Count(FeatureSetByRelationshipName(pad, 'pads_roads'))",
            "pads_roads",
        ),
    ] {
        let judged = judge(script);
        assert!(judged.carried.is_some(), "{:?}", judged.item);
        let detail = &judged.item.detail;
        assert!(
            detail.contains(&format!("reads related rows through {names}")),
            "{detail}"
        );
    }
}

#[test]
fn a_rule_is_refused_when_ptolemy_would_not_find_the_relationship_it_reads() {
    for (script, reason) in [
        (
            "Count(FeatureSetByRelationshipName($feature, 'wells_crews'))",
            "the relationship class wells_crews",
        ),
        (
            "Count(FeatureSetByRelationshipName($feature, 'logs_samples'))",
            "the relationship class logs_samples",
        ),
        (
            "Count(FeatureSetByRelationshipName($feature, 'wells' + '_logs'))",
            "not a string literal",
        ),
        (
            "Count(Reduce(['wells_logs'], FeatureSetByRelationshipName, $feature))",
            "not a string literal",
        ),
    ] {
        let judged = judge(script);
        assert!(judged.carried.is_none(), "{script}");
        assert_eq!(judged.item.verdict.outcome(), Outcome::Unsupported);
        let shortfall = judged.item.verdict.shortfall();
        assert!(shortfall.contains(reason), "{shortfall}");
    }
}
