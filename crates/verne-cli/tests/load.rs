#[path = "../../verne-load/tests/mock/mod.rs"]
mod mock;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};

use mock::{Broken, DELTA_TOKEN, EDITOR_TOKEN, FoundBy, Ptolemy, dataset_id, with_rules};
use verne_core::sidecar::{Action, AttachmentOp, NewAttachment, SIDECAR_FILE, Sidecar};

const PIPE: &str = "00000000-0000-7000-8000-000000000001";

fn write_extraction(directory: &Path, incremental: bool) {
    let sidecar = serde_json::json!({
        "source": { "format": "Esri file geodatabase", "location": "water.gdb", "detail": null },
        "incremental": incremental,
        "datasets": [{
            "source_table": "pipes",
            "features": "pipes.ndjson",
            "object_id_field": "objectid",
            "dataset": {
                "name": "pipes",
                "srid": 4326,
                "geometry_type": "linestring",
                "created_by": "verne-cli test"
            },
            "schema": { "fields": [] },
            "domains": [],
            "subtypes": []
        }],
        "relationships": [],
        "topology_rules": [{
            "topology": "Water_Topology",
            "rule": "lines_must_not_have_dangles",
            "dataset": "pipes",
            "tolerance": 0.001,
            "tolerance_srid": 26919
        }],
        "log": { "operator": "verne-cli test", "extracted_at": "2026-12-22T00:00:00Z", "entries": [] }
    });
    std::fs::write(directory.join(SIDECAR_FILE), sidecar.to_string()).expect("the sidecar");
    let feature = serde_json::json!({
        "type": "insert",
        "feature_id": PIPE,
        "geometry_wkb_hex": "010700000000000000",
        "properties": { "objectid": 7 }
    });
    std::fs::write(directory.join("pipes.ndjson"), feature.to_string()).expect("the features");
}

fn verne_load(directory: &Path, ptolemy: &Ptolemy, token: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_verne"))
        .arg("load")
        .arg(directory)
        .args(["--ptolemy", &ptolemy.url])
        .env("VERNE_PTOLEMY_TOKEN", token)
        .output()
        .expect("verne runs")
}

fn read_sidecar(directory: &Path) -> Sidecar {
    let text = std::fs::read_to_string(directory.join(SIDECAR_FILE)).expect("the sidecar");
    Sidecar::from_json(&text).expect("the sidecar parses")
}

fn logged_reason(directory: &Path) -> String {
    let sidecar = read_sidecar(directory);
    let [entry] = sidecar.log.entries.as_slice() else {
        panic!("{:#?}", sidecar.log.entries);
    };
    let Action::Skipped { reason } = &entry.action else {
        panic!("{entry:#?}");
    };
    reason.clone()
}

const VIOLATION: &str =
    "object 7, feature 00000000-0000-7000-8000-000000000001: has a dangling end";

fn dangling_pipe(found_by: FoundBy) -> Vec<Broken> {
    vec![Broken {
        dataset: "pipes",
        rule: "lines_must_not_have_dangles",
        feature_id: PIPE,
        message: "has a dangling end",
        found_by,
    }]
}

#[test]
fn a_full_load_saves_the_dataset_ids_in_the_sidecar() {
    let directory = tempfile::tempdir().expect("tempdir");
    write_extraction(directory.path(), false);
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    let output = verne_load(directory.path(), &ptolemy, EDITOR_TOKEN);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        read_sidecar(directory.path()).ptolemy_dataset_ids,
        BTreeMap::from([("pipes".to_string(), dataset_id("pipes"))])
    );
}

#[test]
fn a_refused_attachment_is_printed_and_the_dataset_ids_are_saved() {
    let directory = tempfile::tempdir().expect("tempdir");
    write_extraction(directory.path(), false);
    let mut sidecar = read_sidecar(directory.path());
    sidecar.attachments = vec![AttachmentOp::Add(NewAttachment {
        dataset: "pipes".into(),
        feature_id: PIPE.into(),
        name: "site.jpg".into(),
        content_type: None,
        file: "site.jpg".into(),
        metadata: serde_json::json!({}),
        created_by: "verne-cli test".into(),
        global_id: None,
    })];
    std::fs::write(directory.path().join(SIDECAR_FILE), sidecar.to_json()).expect("the sidecar");
    std::fs::write(directory.path().join("site.jpg"), vec![0; 2 * 1024 * 1024]).expect("the blob");
    let ptolemy = with_rules(&[], Vec::new(), Vec::new());

    let output = verne_load(directory.path(), &ptolemy, EDITOR_TOKEN);

    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(printed.contains("site.jpg"), "{printed}");
    assert_eq!(
        read_sidecar(directory.path()).ptolemy_dataset_ids,
        BTreeMap::from([("pipes".to_string(), dataset_id("pipes"))])
    );
}

#[test]
fn a_dropped_topology_rule_is_printed_and_added_to_the_extraction_log() {
    let directory = tempfile::tempdir().expect("tempdir");
    write_extraction(directory.path(), false);
    let ptolemy = with_rules(
        &[],
        Vec::new(),
        dangling_pipe(FoundBy::TopologyRuleOfSubtype(None)),
    );

    let output = verne_load(directory.path(), &ptolemy, EDITOR_TOKEN);

    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(printed.contains("was not carried"), "{printed}");
    assert!(printed.contains(VIOLATION), "{printed}");
    let reason = logged_reason(directory.path());
    assert!(reason.contains("not carried"), "{reason}");
    assert!(reason.contains(VIOLATION), "{reason}");
}

#[test]
fn a_refused_delta_is_printed_and_added_to_the_extraction_log() {
    let directory = tempfile::tempdir().expect("tempdir");
    write_extraction(directory.path(), true);
    let mut delta = read_sidecar(directory.path());
    delta.ptolemy_dataset_ids = BTreeMap::from([("pipes".to_string(), dataset_id("pipes"))]);
    std::fs::write(directory.path().join(SIDECAR_FILE), delta.to_json()).expect("the sidecar");
    let ptolemy = with_rules(&["pipes"], Vec::new(), dangling_pipe(FoundBy::EveryCheck));

    let output = verne_load(directory.path(), &ptolemy, DELTA_TOKEN);

    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(printed.contains(VIOLATION), "{printed}");
    assert!(logged_reason(directory.path()).contains(VIOLATION));
    assert!(ptolemy.matching("POST", "/commit").is_empty());
}
