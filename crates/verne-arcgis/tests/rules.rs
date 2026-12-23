mod common;

use common::{Fake, ROOT, logs_table, service_root, wells_layer};
use serde_json::{Value, json};
use verne_arcgis::{ArcgisSource, Extraction};
use verne_core::sidecar::Action;
use verne_core::{AttributeRuleType, Item, ItemKind, Outcome, Source};

const OPERATOR: &str = "operator@example.test";
const WELLS_ID: &str = "{82320EDC-6493-4D52-9F31-F226E7A8801F}";
const LOGS_ID: &str = "{546CA358-678C-4BB5-8C58-7154EC668DF1}";

fn rule(name: &str, kind: &str, script: &str) -> Value {
    // an 11.3 service answers queryDataElements with these properties
    json!({
        "id": 8,
        "name": name,
        "type": kind,
        "evaluationOrder": 1,
        "fieldName": "",
        "subtypeCode": -1,
        "description": "",
        "errorNumber": -1,
        "errorMessage": "",
        "userEditable": true,
        "isEnabled": true,
        "referencesExternalService": false,
        "excludeFromClientEvaluation": false,
        "scriptExpression": script,
        "triggeringEvents": ["esriARTEInsert", "esriARTEUpdate"],
        "checkParameters": { "type": "PropertySet", "propertySetItems": [] },
        "category": -1,
        "severity": -1,
        "tags": "",
        "batch": false,
        "requiredGeodatabaseClientVersion": "12.3",
        "creationTime": 1695043075000i64
    })
}

fn rules() -> Vec<Value> {
    let mut first_log = rule(
        "First log",
        "esriARTCalculation",
        &format!(
            "// Triggers: Insert, Update\nvar logs = FeatureSetByName($datastore, \"{LOGS_ID}\", [\"note\"], true)\n\nif(logs == null || Count(logs) == 0) {{\n  return null\n}}\n\nreturn First(logs).well_id\n"
        ),
    );
    first_log["fieldName"] = json!("depth");
    first_log["excludeFromClientEvaluation"] = json!(true);
    let mut depth_limit = rule(
        "Depth limit",
        "esriARTConstraint",
        "$feature.depth < 35 && ($feature.drilled == null || $feature.drilled > Date(2000, 0, 1))",
    );
    depth_limit["errorNumber"] = json!(7);
    depth_limit["errorMessage"] = json!("too deep");
    let mut unreadable = rule("No flag", "esriARTCalculation", "1");
    unreadable
        .as_object_mut()
        .expect("a rule is an object")
        .remove("isEnabled");
    vec![
        first_log,
        depth_limit,
        rule(
            "ID Sequence",
            "esriARTCalculation",
            "var new_id = NextSequenceValue(\"Owner.Test_Seq\");\nreturn new_id\n",
        ),
        rule(
            "Unpublished",
            "esriARTCalculation",
            "Count(FeatureSetByName($datastore, \"{11111111-2222-3333-4444-555555555555}\"))",
        ),
        unreadable,
    ]
}

fn wells_page(params: &[(&str, String)]) -> Vec<u8> {
    let param = |name: &str| params.iter().find(|(held, _)| *held == name);
    let row = |oid: i64, status: i64, depth: f64| {
        json!({
            "attributes": { "objectid": oid, "status": status, "depth": depth, "drilled": null },
            "geometry": { "x": 3.5, "y": 50.1 }
        })
    };
    let answer = match param("returnCountOnly") {
        Some(_) => json!({ "count": 3 }),
        None => json!({ "features": [row(1, 1, 12.5), row(2, 2, 30.0), row(3, 1, 40.0)] }),
    };
    answer.to_string().into_bytes()
}

fn logs_page(params: &[(&str, String)]) -> Vec<u8> {
    let answer = match params.iter().any(|(name, _)| *name == "returnCountOnly") {
        true => json!({ "count": 1 }),
        false => {
            json!({ "features": [{ "attributes": { "objectid": 1, "well_id": 1, "note": "a" } }] })
        }
    };
    answer.to_string().into_bytes()
}

fn fake(rules: Vec<Value>) -> Fake {
    let mut root = service_root();
    root["supportsQueryDataElements"] = json!(true);
    let mut wells = wells_layer();
    wells["hasAttachments"] = json!(false);
    Fake::new()
        .json("", root)
        .json("/0", wells)
        .json("/1", logs_table())
        .answering("/0/query", wells_page)
        .answering("/1/query", logs_page)
        .answering("/queryDataElements", move |params| {
            assert!(
                params
                    .iter()
                    .any(|(name, value)| *name == "layers" && value == "[0,1]"),
                "{params:?}"
            );
            json!({
                "layerDataElements": [
                    { "layerId": 0, "dataElement": { "catalogID": WELLS_ID, "attributeRules": rules } },
                    { "layerId": 1, "dataElement": { "catalogID": LOGS_ID, "attributeRules": null } }
                ]
            })
            .to_string()
            .into_bytes()
        })
}

fn open(fake: Fake) -> ArcgisSource {
    ArcgisSource::open_with(Box::new(fake), ROOT).expect("the fixture opens")
}

fn extract(rules: Vec<Value>) -> (Extraction, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("tempdir");
    let extraction = open(fake(rules))
        .extract(directory.path(), OPERATOR)
        .expect("the fixture extracts");
    (extraction, directory)
}

fn row<'a>(items: &'a [Item], needle: &str) -> &'a Item {
    items
        .iter()
        .find(|item| item.detail.contains(needle))
        .unwrap_or_else(|| panic!("no row mentioning {needle} in {items:#?}"))
}

#[test]
fn each_rule_of_the_service_gets_a_verdict() {
    let items = open(fake(rules())).inventory().expect("inventories");

    let first_log = row(&items, "\"First log\"");
    assert_eq!(first_log.location, "Wells");
    assert!(
        first_log
            .detail
            .contains("reads Logs, so loading it needs `verne load --project`"),
        "{}",
        first_log.detail
    );
    // -1 is no category and an empty property set is no check parameters
    assert_eq!(
        first_log.verdict.shortfall(),
        "the rule is excluded from evaluation in the client, and ptolemy has no field for that flag; it evaluates every rule on the server"
    );
    assert_eq!(
        row(&items, "\"Depth limit\"").verdict.outcome(),
        Outcome::Faithful
    );
    for (name, reason) in [
        ("ID Sequence", "NextSequenceValue"),
        ("Unpublished", "none of the classes this source extracts"),
        ("No flag", "isEnabled"),
    ] {
        let refused = row(&items, &format!("\"{name}\""));
        assert_eq!(refused.verdict.outcome(), Outcome::Unsupported, "{name}");
        assert!(
            refused.verdict.shortfall().contains(reason),
            "{}",
            refused.verdict.shortfall()
        );
    }
}

#[test]
fn carried_rules_and_the_rows_breaking_them_reach_the_sidecar() {
    let (extraction, _directory) = extract(rules());
    let wells = extraction.sidecar.dataset("Wells").expect("the layer");
    assert_eq!(wells.dataset.source_catalog_id.as_deref(), Some(WELLS_ID));
    assert_eq!(wells.dataset.native_srid, Some(3857));

    let names: Vec<&str> = wells
        .attribute_rules
        .iter()
        .map(|rule| rule.name.as_str())
        .collect();
    assert_eq!(names, ["First log", "Depth limit"]);
    let limit = &wells.attribute_rules[1];
    assert_eq!(limit.rule_type, AttributeRuleType::Constraint);
    assert_eq!(limit.trigger_event, "insert,update");
    assert_eq!(limit.error_number, Some(7));
    assert_eq!(limit.severity, None);

    let breaking: Vec<(&str, Option<i64>, &str)> = extraction
        .sidecar
        .breaking_rows
        .iter()
        .map(|row| (row.rule.as_str(), row.object_id, row.message.as_str()))
        .collect();
    assert_eq!(
        breaking,
        [
            (
                "subtype of status",
                Some(2),
                "field 'status' value 2 is not a subtype code"
            ),
            ("Depth limit", Some(3), "too deep"),
        ]
    );
}

#[test]
fn rules_that_need_ptolemy_to_read_rows_are_carried_and_not_checked() {
    let constraint = |name: &str, script: &str| {
        let mut rule = rule(name, "esriARTConstraint", script);
        rule["errorMessage"] = json!("refused");
        rule
    };
    let (extraction, _directory) = extract(vec![
        constraint(
            "Has logs",
            "Count(FeatureSetByRelationshipName($feature, \"wells_logs\")) > 5",
        ),
        constraint(
            "First is shallow",
            "Count(Filter(Top($featureSet, 1), \"depth > 1000\")) == 0",
        ),
    ]);
    let wells = extraction.sidecar.dataset("Wells").expect("the layer");
    let carried: Vec<&str> = wells
        .attribute_rules
        .iter()
        .map(|rule| rule.name.as_str())
        .collect();
    assert_eq!(carried, ["Has logs", "First is shallow"]);
    for name in carried {
        let breaking = &extraction.sidecar.breaking_rows;
        assert!(breaking.iter().all(|row| row.rule != name), "{breaking:?}");
        let logged = format!("rows checked against attribute rule \"{name}\"");
        assert!(
            extraction
                .sidecar
                .log
                .entries
                .iter()
                .any(|entry| entry.detail == logged),
            "{name}"
        );
    }
}

#[test]
fn a_delta_names_the_rules_that_changed_since_the_full_extraction() {
    let (_full, previous) = extract(rules());
    let mut now = rules();
    now[0]["description"] = json!("reworded");
    now.remove(1);
    let directory = tempfile::tempdir().expect("tempdir");
    let delta = open(fake(now))
        .extract_since(directory.path(), OPERATOR, previous.path())
        .expect("the delta runs");

    let reason = |needle: &str| {
        let entry = delta
            .sidecar
            .log
            .entries
            .iter()
            .find(|entry| entry.kind == ItemKind::AttributeSchema && entry.detail.contains(needle))
            .unwrap_or_else(|| panic!("no entry for {needle}"));
        match &entry.action {
            Action::Skipped { reason } => reason.clone(),
            other => panic!("a delta carried {needle}: {other:?}"),
        }
    };
    assert!(
        reason("\"First log\"").contains("added or changed"),
        "{}",
        reason("\"First log\"")
    );
    assert!(
        reason("\"Depth limit\", removed").contains("removes no rule"),
        "{}",
        reason("\"Depth limit\", removed")
    );
    let held: Vec<&str> = delta
        .sidecar
        .dataset("Wells")
        .expect("the layer")
        .attribute_rules
        .iter()
        .map(|rule| rule.name.as_str())
        .collect();
    assert_eq!(held, ["First log", "Depth limit"]);
}

#[test]
fn a_service_that_does_not_list_its_rules_says_so() {
    let mut root = service_root();
    root["supportsQueryDataElements"] = json!(false);
    let source = open(
        Fake::new()
            .json("", root)
            .json("/0", wells_layer())
            .json("/1", logs_table())
            .answering("/0/query", wells_page)
            .answering("/1/query", logs_page),
    );
    let items = source.inventory().expect("inventories");
    let hidden = row(&items, "attribute rules");
    assert_eq!(hidden.verdict.outcome(), Outcome::Unsupported);
    assert!(
        hidden.verdict.shortfall().contains("unknown"),
        "{}",
        hidden.verdict.shortfall()
    );
}

#[test]
fn a_topology_layer_is_one_row_and_its_error_layers_none() {
    let layer = |id: i64, name: &str, kind: &str, members: Value| json!({ "id": id, "name": name, "type": kind, "subLayerIds": members, "fields": null });
    let mut root = service_root();
    root["layers"] = json!([
        { "id": 0, "name": "Wells" },
        { "id": 5, "name": "Water Topology" },
        { "id": 6, "name": "Point Errors" }
    ]);
    root["controllerDatasetLayers"] = json!({ "topologyLayerIds": [5] });
    // neither /5/query nor /6/query has a route, so asking for rows panics
    let source = open(
        Fake::new()
            .json("", root)
            .json("/0", wells_layer())
            .json("/1", logs_table())
            .json(
                "/5",
                layer(5, "Water Topology", "Topology Layer", json!([6])),
            )
            .json("/6", layer(6, "Point Errors", "Feature Layer", json!(null)))
            .answering("/0/query", wells_page)
            .answering("/1/query", logs_page),
    );
    let items = source.inventory().expect("inventories");
    let topology = row(&items, "topology layer");
    assert_eq!(topology.location, "Water Topology");
    assert!(
        topology.detail.contains("Point Errors"),
        "{}",
        topology.detail
    );
    assert_eq!(topology.verdict.outcome(), Outcome::Unsupported);
    assert!(
        !items.iter().any(|item| item.location == "Point Errors"),
        "{items:#?}"
    );
    let detail = source.describe().detail.expect("a detail");
    assert!(
        detail.starts_with("1 layer, 1 table, 1 topology layer"),
        "{detail}"
    );
}
