mod mock;

use std::collections::BTreeMap;
use std::time::Duration;

use mock::{Ptolemy, ok};
use verne_core::SourceDescription;
use verne_core::sidecar::{DatasetPlan, ExtractionLog, NewDataset, NewSchema, Sidecar};
use verne_load::{LoadError, Loader};

#[test]
#[ignore = "takes 31 seconds"]
fn a_request_slower_than_30_seconds_is_answered() {
    let ptolemy = Ptolemy::answering(|_| {
        std::thread::sleep(Duration::from_secs(31));
        ok(&serde_json::json!([]))
    });
    let sidecar = Sidecar {
        source: SourceDescription::new("ArcGIS Feature Service", "the slow answer test"),
        incremental: true,
        ptolemy_dataset_ids: BTreeMap::from([("wells".to_string(), "dataset-wells".to_string())]),
        geopackage: None,
        datasets: vec![DatasetPlan {
            source_table: "wells".into(),
            layer: None,
            features: None,
            object_id_field: None,
            drawing_info: None,
            dataset: NewDataset {
                name: "wells".into(),
                srid: 4326,
                geometry_type: "point".into(),
                created_by: "verne-load test".into(),
                native_srid: None,
                native_crs_wkt: None,
                source_catalog_id: None,
            },
            schema: NewSchema { fields: Vec::new() },
            domains: Vec::new(),
            subtypes: Vec::new(),
            attribute_rules: Vec::new(),
        }],
        relationships: Vec::new(),
        attachments: Vec::new(),
        log: ExtractionLog::new("verne-load test"),
        topology_rules: Vec::new(),
        breaking_rows: Vec::new(),
    };
    let directory = tempfile::tempdir().expect("tempdir");
    let error = Loader::new(&ptolemy.url, "a-token")
        .expect("the URL is one ptolemy could be at")
        .load(&sidecar, directory.path())
        .expect_err("the slow answer lists no branch");
    assert!(matches!(error, LoadError::MissingBranch { .. }), "{error}");
}
