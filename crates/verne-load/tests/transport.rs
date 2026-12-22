mod mock;

use std::time::Duration;

use mock::{Ptolemy, ok};
use verne_core::SourceDescription;
use verne_core::sidecar::{ExtractionLog, Sidecar};
use verne_load::Loader;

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
        geopackage: None,
        datasets: Vec::new(),
        relationships: Vec::new(),
        attachments: Vec::new(),
        log: ExtractionLog::new("verne-load test"),
        topology_rules: Vec::new(),
        breaking_rows: Vec::new(),
    };
    let directory = tempfile::tempdir().expect("tempdir");
    Loader::new(&ptolemy.url, "a-token")
        .expect("the URL is one ptolemy could be at")
        .load(&sidecar, directory.path())
        .expect("the slow answer is read");
}
