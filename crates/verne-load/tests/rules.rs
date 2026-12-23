mod mock;

use std::collections::BTreeMap;
use std::path::Path;

use mock::{
    Broken, DELTA_TOKEN, EDITOR_TOKEN, FoundBy, Ptolemy, branch_id, dataset_id, with_rules,
};
use verne_core::SourceDescription;
use verne_core::sidecar::{
    Action, AttachmentOp, AttributeRuleType, BreakingRow, DatasetPlan, ExtractionLog, FeatureOp,
    MAX_FEATURE_BYTES, NewAttachment, NewAttributeRule, NewDataset, NewDomain, NewFeature,
    NewField, NewRelationship, NewSchema, NewSubtype, NewTopologyRule, Sidecar, TopologyRuleKind,
    UpdateFeature,
};
use verne_load::{LoadError, Loaded, Loader, log_refused_rows};

const PIPE: &str = "00000000-0000-7000-8000-000000000001";
const WELL: &str = "00000000-0000-7000-8000-000000000002";
const PROJECT: &str = "99999999-9999-4999-8999-999999999999";
const WELLS_CATALOG_ID: &str = "0a0a0a0a-1111-4222-8333-444444444444";

fn dataset(name: &str, geometry_type: &str) -> DatasetPlan {
    DatasetPlan {
        source_table: name.into(),
        layer: None,
        features: None,
        object_id_field: Some("objectid".into()),
        drawing_info: None,
        dataset: NewDataset {
            name: name.into(),
            srid: 4326,
            geometry_type: geometry_type.into(),
            created_by: "verne-load test".into(),
            native_srid: None,
            native_crs_wkt: None,
            source_catalog_id: None,
        },
        schema: NewSchema { fields: Vec::new() },
        domains: Vec::new(),
        subtypes: Vec::new(),
        attribute_rules: Vec::new(),
    }
}

fn sidecar(datasets: Vec<DatasetPlan>) -> Sidecar {
    Sidecar {
        source: SourceDescription::new("Esri file geodatabase", "the rules load test"),
        incremental: false,
        ptolemy_dataset_ids: BTreeMap::new(),
        geopackage: None,
        datasets,
        relationships: Vec::new(),
        attachments: Vec::new(),
        topology_rules: Vec::new(),
        breaking_rows: Vec::new(),
        log: ExtractionLog::new("verne-load test"),
    }
}

fn insert(feature_id: &str, object_id: i64) -> FeatureOp {
    FeatureOp::Insert(NewFeature {
        feature_id: feature_id.into(),
        geometry_wkb_hex: "010700000000000000".into(),
        properties: serde_json::Map::from_iter([("objectid".into(), object_id.into())]),
        native_geometry_wkb_hex: None,
        native_srid: None,
        native_crs_wkt: None,
    })
}

fn update(feature_id: &str, object_id: i64) -> FeatureOp {
    FeatureOp::Update(UpdateFeature {
        feature_id: feature_id.into(),
        geometry_wkb_hex: None,
        properties: Some(serde_json::Map::from_iter([(
            "objectid".into(),
            object_id.into(),
        )])),
        native_geometry_wkb_hex: None,
        native_srid: None,
        native_crs_wkt: None,
    })
}

fn write_features(plan: &mut DatasetPlan, directory: &Path, operations: &[FeatureOp]) {
    let relative = format!("features-{}.ndjson", plan.dataset.name);
    let lines: Vec<String> = operations
        .iter()
        .map(|operation| serde_json::to_string(operation).expect("an operation serialises"))
        .collect();
    std::fs::write(directory.join(&relative), lines.join("\n")).expect("the feature file");
    plan.features = Some(relative);
}

fn topology_rule(rule: TopologyRuleKind, dataset: &str) -> NewTopologyRule {
    NewTopologyRule {
        topology: "Water_Topology".into(),
        rule,
        dataset: dataset.into(),
        subtype_code: None,
        covering_dataset: None,
        covering_subtype_code: None,
        tolerance: 0.001,
        tolerance_srid: Some(26919),
        tolerance_crs_wkt: None,
    }
}

fn endpoints_on_wells() -> NewTopologyRule {
    NewTopologyRule {
        covering_dataset: Some("wells".into()),
        ..topology_rule(TopologyRuleKind::LineEndpointsMustBeCoveredBy, "pipes")
    }
}

fn attribute_rule(name: &str, expression: &str) -> NewAttributeRule {
    NewAttributeRule {
        name: name.into(),
        rule_type: AttributeRuleType::Constraint,
        trigger_event: "insert".into(),
        field_name: None,
        expression: expression.into(),
        error_message: Some("refused".into()),
        enabled: true,
        execution_order: 1,
        subtype_codes: None,
        triggering_fields: None,
        is_editable: true,
        error_number: None,
        severity: None,
        description: None,
        batch: false,
    }
}

fn load(ptolemy: &Ptolemy, token: &str, sidecar: &Sidecar, directory: &Path) -> Loaded {
    try_load(ptolemy, token, sidecar, directory).expect("the sidecar loads")
}

fn try_load(
    ptolemy: &Ptolemy,
    token: &str,
    sidecar: &Sidecar,
    directory: &Path,
) -> Result<Loaded, LoadError> {
    Loader::new(&ptolemy.url, token)
        .expect("the URL is one ptolemy could be at")
        .load(sidecar, directory)
}

fn routes(ptolemy: &Ptolemy) -> Vec<String> {
    ptolemy
        .calls()
        .into_iter()
        .map(|(method, path)| format!("{method} {}", path.trim_start_matches("/api/v1/")))
        .collect()
}

fn water(directory: &Path) -> Sidecar {
    let mut pipes = dataset("pipes", "linestring");
    write_features(&mut pipes, directory, &[insert(PIPE, 7)]);
    let mut wells = dataset("wells", "point");
    write_features(&mut wells, directory, &[insert(WELL, 8)]);
    sidecar(vec![pipes, wells])
}

#[test]
fn a_full_load_checks_topology_before_the_features_and_creates_rules_last() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = water(directory.path());
    let pipes = &mut sidecar.datasets[0];
    pipes.domains = vec![NewDomain::coded("materials", "string", [("P", "PVC")])];
    pipes.schema = NewSchema {
        fields: vec![NewField {
            name: "material".into(),
            field_type: "string".into(),
            required: false,
            alias: None,
            domain: Some("materials".into()),
        }],
    };
    pipes.drawing_info = Some(serde_json::json!({}));
    pipes.subtypes = vec![NewSubtype {
        subtype_field: "kind".into(),
        name: "Main".into(),
        code: 1,
        is_default: true,
        default_values: serde_json::Map::new(),
        domain_assignments: BTreeMap::new(),
    }];
    pipes.attribute_rules = vec![attribute_rule("has material", "true")];
    sidecar.relationships = vec![NewRelationship {
        name: "wells_pipes".into(),
        origin_dataset: "wells".into(),
        destination_dataset: "pipes".into(),
        origin_primary_key: "well_no".into(),
        origin_foreign_key: "well_id".into(),
        mapping: None,
        cardinality: "one_to_many".into(),
        forward_label: "feeds".into(),
        backward_label: "fed by".into(),
        is_composite: false,
    }];
    std::fs::write(directory.path().join("photo.png"), b"bytes").expect("the blob");
    sidecar.attachments = vec![AttachmentOp::Add(NewAttachment {
        dataset: "wells".into(),
        feature_id: WELL.into(),
        name: "photo.png".into(),
        content_type: None,
        file: "photo.png".into(),
        metadata: serde_json::json!({}),
        created_by: "verne-load test".into(),
        global_id: None,
    })];
    sidecar.topology_rules = vec![endpoints_on_wells()];
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    let loaded = load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path());

    assert_eq!(
        routes(&ptolemy),
        [
            "POST datasets",
            "POST datasets/dataset-pipes/domains",
            "PUT datasets/dataset-pipes/schema",
            "POST datasets/dataset-pipes/symbology",
            "POST datasets/dataset-pipes/subtypes",
            "POST datasets/dataset-pipes/branches",
            "POST datasets",
            "POST datasets/dataset-wells/branches",
            "POST checks",
            "POST checks/check-4/edits",
            "POST checks/check-4/edits",
            "POST checks/check-4/topology-rules",
            "POST checks/check-4/run",
            "POST branches/branch-pipes/commit",
            "POST branches/branch-wells/commit",
            "POST datasets/dataset-wells/relationships",
            &format!("POST branches/branch-wells/features/{WELL}/attachments"),
            "POST datasets/dataset-pipes/attribute-rules",
            "POST datasets/dataset-pipes/topology-rules",
        ]
    );
    let checked: Vec<String> = ptolemy
        .matching("POST", "/edits")
        .iter()
        .map(|seen| seen.json()["branch_id"].as_str().expect("an id").into())
        .collect();
    assert_eq!(checked, [branch_id("wells"), branch_id("pipes")]);
    let created = ptolemy
        .call("POST", "/api/v1/datasets/dataset-pipes/topology-rules")
        .json();
    assert_eq!(created["rule"], "line_endpoints_must_be_covered_by");
    assert_eq!(created["covering_dataset_id"], dataset_id("wells"));
    assert_eq!(created["tolerance"], 0.001);
    assert_eq!(created["tolerance_srid"], 26919);
    assert_eq!(loaded.topology_rules.len(), 1);
    assert_eq!(loaded.attribute_rules.len(), 1);
    assert!(loaded.dropped_topology_rules.is_empty());
    for commit in ptolemy.matching("POST", "/commit") {
        assert_eq!(commit.json()["skip_calculation_rules"], false);
    }
}

#[test]
fn a_full_load_records_attachments_that_are_too_large_and_still_creates_the_rules() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = water(directory.path());
    sidecar.datasets[0].attribute_rules = vec![attribute_rule("has material", "true")];
    sidecar.topology_rules = vec![endpoints_on_wells()];
    std::fs::write(
        directory.path().join("survey.tif"),
        vec![0; 24 * 1024 * 1024],
    )
    .expect("the blob");
    std::fs::write(directory.path().join("site.jpg"), vec![0; 2 * 1024 * 1024]).expect("the blob");
    std::fs::write(directory.path().join("photo.png"), b"bytes").expect("the blob");
    let attachment = |name: &str| {
        AttachmentOp::Add(NewAttachment {
            dataset: "wells".into(),
            feature_id: WELL.into(),
            name: name.into(),
            content_type: None,
            file: name.into(),
            metadata: serde_json::json!({}),
            created_by: "verne-load test".into(),
            global_id: None,
        })
    };
    sidecar.attachments = vec![
        attachment("survey.tif"),
        attachment("site.jpg"),
        attachment("photo.png"),
    ];
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    let loaded = load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path());

    let uploaded: Vec<serde_json::Value> = ptolemy
        .matching("POST", "/attachments")
        .iter()
        .map(|seen| seen.json()["name"].clone())
        .collect();
    assert_eq!(uploaded, ["site.jpg", "photo.png"]);
    let [unsent, refused] = loaded.attachment_ops.unmatched.as_slice() else {
        panic!("{:#?}", loaded.attachment_ops);
    };
    for part in ["survey.tif", WELL, "25165824", "33554432"] {
        assert!(unsent.contains(part), "{unsent}");
    }
    assert!(
        refused.contains("site.jpg") && refused.contains(WELL),
        "{refused}"
    );
    assert_eq!(loaded.attachment_ops.added, 1);
    assert_eq!(loaded.attachments.keys().collect::<Vec<_>>(), ["photo.png"]);
    assert_eq!(loaded.attribute_rules.len(), 1);
    assert_eq!(loaded.topology_rules.len(), 1);
}

#[test]
fn only_the_topology_rule_that_fails_its_check_is_dropped() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = water(directory.path());
    let dangles = |subtype_code| NewTopologyRule {
        subtype_code,
        ..topology_rule(TopologyRuleKind::LinesMustNotHaveDangles, "pipes")
    };
    sidecar.topology_rules = vec![dangles(Some(1)), dangles(Some(2)), endpoints_on_wells()];
    let ptolemy = with_rules(
        &[],
        Vec::new(),
        vec![Broken {
            dataset: "pipes",
            rule: "lines_must_not_have_dangles",
            feature_id: PIPE,
            message: "has a dangling end at 1 2",
            found_by: FoundBy::TopologyRuleOfSubtype(Some(2)),
        }],
    );

    let loaded = load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path());

    let created: Vec<(String, serde_json::Value)> = ptolemy
        .matching("POST", "dataset-pipes/topology-rules")
        .iter()
        .map(|seen| {
            let body = seen.json();
            (
                body["rule"].as_str().expect("a rule").into(),
                body["subtype_code"].clone(),
            )
        })
        .collect();
    assert_eq!(
        created,
        [
            ("lines_must_not_have_dangles".into(), 1.into()),
            (
                "line_endpoints_must_be_covered_by".into(),
                serde_json::Value::Null
            ),
        ]
    );
    let [dropped] = loaded.dropped_topology_rules.as_slice() else {
        panic!("{:#?}", loaded.dropped_topology_rules);
    };
    assert_eq!(dropped.rule, sidecar.topology_rules[1]);
    assert_eq!(
        dropped.rows,
        [BreakingRow {
            dataset: "pipes".into(),
            rule: "lines_must_not_have_dangles".into(),
            object_id: Some(7),
            feature_id: PIPE.into(),
            message: "has a dangling end at 1 2".into(),
        }]
    );
    assert_eq!(loaded.features.len(), 2);

    dropped.log(&mut sidecar.log);
    dropped.log(&mut sidecar.log);
    let [entry] = sidecar.log.entries.as_slice() else {
        panic!("{:#?}", sidecar.log.entries);
    };
    assert_eq!(entry.location, "Water_Topology");
    let Action::Skipped { reason } = &entry.action else {
        panic!("{entry:#?}");
    };
    assert!(reason.contains("not carried"), "{reason}");
    assert!(
        reason.contains(&format!(
            "object 7, feature {PIPE}: has a dangling end at 1 2"
        )),
        "{reason}"
    );
}

#[test]
fn a_topology_rule_on_an_empty_dataset_is_created_without_a_check() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = sidecar(vec![dataset("pipes", "linestring")]);
    write_features(&mut sidecar.datasets[0], directory.path(), &[]);
    sidecar.topology_rules = vec![topology_rule(
        TopologyRuleKind::LinesMustNotHaveDangles,
        "pipes",
    )];
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    let loaded = load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path());

    assert_eq!(loaded.topology_rules.len(), 1);
    assert!(ptolemy.matching("POST", "/checks").is_empty());
}

#[test]
fn a_violation_of_another_rule_in_the_topology_check_fails_the_load() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = water(directory.path());
    sidecar.topology_rules = vec![endpoints_on_wells()];
    let ptolemy = with_rules(
        &[],
        Vec::new(),
        vec![Broken {
            dataset: "wells",
            rule: "domain",
            feature_id: WELL,
            message: "field 'depth' value 9 is not in domain 'depths'",
            found_by: FoundBy::EveryCheck,
        }],
    );

    let error = try_load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path())
        .expect_err("a domain violation is no topology rule's");

    assert!(
        error
            .to_string()
            .contains("wells: domain: object 8, feature"),
        "{error}"
    );
    assert!(ptolemy.matching("POST", "/commit").is_empty());
}

#[test]
fn a_check_larger_than_one_body_is_sent_in_several() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = sidecar(vec![dataset("pipes", "linestring")]);
    let large = |object_id: i64| {
        let mut feature = insert(&format!("{PIPE}-{object_id}"), object_id);
        if let FeatureOp::Insert(held) = &mut feature {
            held.properties
                .insert("notes".into(), "x".repeat(MAX_FEATURE_BYTES * 2 / 3).into());
        }
        feature
    };
    write_features(
        &mut sidecar.datasets[0],
        directory.path(),
        &[large(1), large(2), large(3), large(4)],
    );
    sidecar.topology_rules = vec![topology_rule(
        TopologyRuleKind::LinesMustNotSelfIntersect,
        "pipes",
    )];
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path());

    let sent: usize = ptolemy
        .matching("POST", "/edits")
        .iter()
        .map(|seen| seen.json()["operations"].as_array().expect("ops").len())
        .sum();
    assert_eq!(sent, 4);
    assert_eq!(ptolemy.matching("POST", "/edits").len(), 4);
}

// ─── Deltas ──────────────────────────────────────────────────────────

fn water_delta(directory: &Path) -> Sidecar {
    let mut delta = water(directory);
    delta.incremental = true;
    delta.ptolemy_dataset_ids =
        BTreeMap::from(["pipes", "wells"].map(|name| (name.to_string(), dataset_id(name))));
    write_features(&mut delta.datasets[0], directory, &[update(PIPE, 7)]);
    delta
}

fn loaded_endpoint_rule() -> serde_json::Value {
    serde_json::json!({
        "id": "rule",
        "dataset_id": dataset_id("pipes"),
        "rule": "line_endpoints_must_be_covered_by",
        "covering_dataset_id": dataset_id("wells"),
    })
}

#[test]
fn a_delta_is_checked_whole_and_committed_without_calculation_rules() {
    let directory = tempfile::tempdir().expect("tempdir");
    let sidecar = water_delta(directory.path());
    let ptolemy = with_rules(
        &["pipes", "wells"],
        vec![loaded_endpoint_rule()],
        Vec::new(),
    );

    load(&ptolemy, DELTA_TOKEN, &sidecar, directory.path());

    let writes: Vec<String> = routes(&ptolemy)
        .into_iter()
        .filter(|route| route.starts_with("POST"))
        .collect();
    assert_eq!(
        writes,
        [
            "POST checks",
            "POST checks/check-1/edits",
            "POST checks/check-1/edits",
            "POST checks/check-1/run",
            "POST branches/branch-wells/commit",
            "POST branches/branch-pipes/commit",
        ]
    );
    let edits = ptolemy.matching("POST", "/edits");
    assert_eq!(edits[0].json()["branch_id"], branch_id("wells"));
    assert_eq!(
        edits[1].json()["operations"][0]["feature_id"],
        PIPE,
        "{:?}",
        edits[1]
    );
    let flags = ptolemy
        .matching("POST", "/commit")
        .into_iter()
        .chain(ptolemy.matching("POST", "/checks"));
    for request in flags {
        assert_eq!(
            request.json()["skip_calculation_rules"],
            true,
            "{request:?}"
        );
    }
}

#[test]
fn a_delta_with_any_violation_commits_nothing() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = water_delta(directory.path());
    let broken = |dataset, rule, feature_id, message| Broken {
        dataset,
        rule,
        feature_id,
        message,
        found_by: FoundBy::EveryCheck,
    };
    let ptolemy = with_rules(
        &["pipes", "wells"],
        vec![loaded_endpoint_rule()],
        vec![
            broken(
                "pipes",
                "line_endpoints_must_be_covered_by",
                PIPE,
                "has an end at 1 2",
            ),
            broken("wells", "has depth", WELL, "depth is required"),
        ],
    );

    let error = try_load(&ptolemy, DELTA_TOKEN, &sidecar, directory.path())
        .expect_err("the delta breaks two rules");

    assert!(ptolemy.matching("POST", "/commit").is_empty());
    let text = error.to_string();
    let LoadError::CheckRefused(rows) = error else {
        panic!("{text}");
    };
    for line in [
        format!("pipes: line_endpoints_must_be_covered_by: object 7, feature {PIPE}: has an end"),
        format!("wells: has depth: object 8, feature {WELL}: depth is required"),
    ] {
        assert!(text.contains(&line), "{text}");
    }
    log_refused_rows(&mut sidecar.log, &rows);
    assert_eq!(sidecar.log.entries.len(), 2);
    assert_eq!(sidecar.log.counts().skipped, 2);
}

#[test]
fn a_delta_without_the_delta_scope_names_it() {
    let directory = tempfile::tempdir().expect("tempdir");
    let sidecar = water_delta(directory.path());
    let ptolemy = with_rules(&["pipes", "wells"], Vec::new(), Vec::new());

    let error = try_load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path())
        .expect_err("an editor token has no scopes");

    assert!(
        error
            .to_string()
            .contains("ptolemy:read, ptolemy:write and ptolemy:arcgis-delta"),
        "{error}"
    );
    assert!(ptolemy.matching("POST", "/commit").is_empty());
}

// ─── Refused before the first request ────────────────────────────────

#[test]
fn breaking_rows_fail_the_load_before_its_first_request() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut sidecar = water(directory.path());
    let row = |feature_id: &str, object_id, message: &str| BreakingRow {
        dataset: "wells".into(),
        rule: "depth_range".into(),
        object_id,
        feature_id: feature_id.into(),
        message: message.into(),
    };
    sidecar.breaking_rows = vec![
        row(WELL, Some(8), "9000 is out of range"),
        row(PIPE, None, "-1 is out of range"),
    ];
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    let error = try_load(&ptolemy, EDITOR_TOKEN, &sidecar, directory.path())
        .expect_err("two rows break a domain");

    assert_eq!(routes(&ptolemy), Vec::<String>::new());
    let text = error.to_string();
    for line in [
        format!("wells: depth_range: object 8, feature {WELL}: 9000 is out of range"),
        format!("wells: depth_range: feature {PIPE}: -1 is out of range"),
    ] {
        assert!(text.contains(&line), "{text}");
    }
}

fn pipes_reading(title: &str) -> Sidecar {
    let mut wells = dataset("wells", "point");
    wells.dataset.source_catalog_id = Some(WELLS_CATALOG_ID.into());
    let mut pipes = dataset("pipes", "linestring");
    pipes.dataset.source_catalog_id = Some(PIPE.into());
    pipes.attribute_rules = vec![attribute_rule(
        "near a well",
        &format!("Count(FeatureSetByName($datastore, \"{title}\")) > 0"),
    )];
    sidecar(vec![pipes, wells])
}

#[test]
fn a_rule_reading_another_dataset_needs_a_project() {
    let directory = tempfile::tempdir().expect("tempdir");
    for title in [
        "wells".to_string(),
        format!("{{{}}}", WELLS_CATALOG_ID.to_uppercase()),
    ] {
        let ptolemy = with_rules(&[], Vec::new(), Vec::new());

        let error = try_load(
            &ptolemy,
            EDITOR_TOKEN,
            &pipes_reading(&title),
            directory.path(),
        )
        .expect_err("the datasets share no project");

        let text = error.to_string();
        assert!(text.contains("--project"), "{text}");
        assert!(
            text.contains("rule \"near a well\" of pipes reads wells"),
            "{text}"
        );
        assert_eq!(routes(&ptolemy), Vec::<String>::new());
    }
}

#[test]
fn a_rule_reading_its_own_dataset_needs_no_project() {
    let directory = tempfile::tempdir().expect("tempdir");
    for title in ["pipes".to_string(), format!("{{{PIPE}}}")] {
        let ptolemy = with_rules(&[], Vec::new(), Vec::new());

        let loaded = load(
            &ptolemy,
            EDITOR_TOKEN,
            &pipes_reading(&title),
            directory.path(),
        );

        assert_eq!(loaded.attribute_rules.len(), 1);
    }
}

#[test]
fn a_project_is_attached_to_each_dataset_right_after_it_is_created() {
    let directory = tempfile::tempdir().expect("tempdir");
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    let loaded = Loader::new(&ptolemy.url, EDITOR_TOKEN)
        .expect("the URL is one ptolemy could be at")
        .into_project(PROJECT.parse().expect("a uuid"))
        .load(&pipes_reading("wells"), directory.path())
        .expect("both datasets are in the project");

    assert_eq!(loaded.attribute_rules.len(), 1);
    assert_eq!(
        routes(&ptolemy),
        [
            "POST datasets",
            "PUT datasets/dataset-pipes/project",
            "POST datasets/dataset-pipes/branches",
            "POST datasets",
            "PUT datasets/dataset-wells/project",
            "POST datasets/dataset-wells/branches",
            "POST datasets/dataset-pipes/attribute-rules",
        ]
    );
    assert_eq!(
        ptolemy
            .call("PUT", "/api/v1/datasets/dataset-pipes/project")
            .json(),
        serde_json::json!({ "project_id": PROJECT })
    );
}

#[test]
fn a_delta_takes_no_project() {
    let directory = tempfile::tempdir().expect("tempdir");
    let ptolemy = with_rules(&["pipes", "wells"], Vec::new(), Vec::new());

    let error = Loader::new(&ptolemy.url, DELTA_TOKEN)
        .expect("the URL is one ptolemy could be at")
        .into_project(PROJECT.parse().expect("a uuid"))
        .load(&water_delta(directory.path()), directory.path())
        .expect_err("a delta creates no dataset");

    assert!(matches!(error, LoadError::ProjectOnDelta), "{error}");
    assert_eq!(routes(&ptolemy), Vec::<String>::new());
}
