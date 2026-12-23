//! Extraction of a geodatabase into a sidecar and a log. No ptolemy: every
//! assertion here is about the file verne writes, not about a load.

use std::path::{Path, PathBuf};
use std::process::Command;

use verne_core::sidecar::Action;
use verne_core::{
    AttachmentOp, AttributeRuleType, Item, ItemKind, NewAttributeRule, NewRelationshipMapping,
    Report, SIDECAR_FILE, Sidecar, TopologyRuleKind, Verdict,
};
use verne_gdb::GdbSource;

fn fixture(dir: &Path) -> PathBuf {
    fixture_with(dir, &[])
}

fn fixture_with(dir: &Path, options: &[&str]) -> PathBuf {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixture.py");
    let path = dir.join("fixture.gdb");
    let out = Command::new("python3")
        .arg(&script)
        .arg(&path)
        .args(options)
        .output()
        .expect("python3 runs; the fixture needs the GDAL python bindings");
    assert!(
        out.status.success(),
        "fixture.py failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    path
}

struct Extracted {
    sidecar: Sidecar,
    report: Report,
    geopackage: PathBuf,
    /// Where the extraction landed, so the feature files and the blobs it
    /// names can be read back off disk.
    directory: PathBuf,
    _dir: tempfile::TempDir,
}

fn extract() -> Extracted {
    extract_with(&[])
}

fn extract_with(options: &[&str]) -> Extracted {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = GdbSource::open(fixture_with(dir.path(), options)).expect("the fixture opens");
    let report = Report::build(&source).expect("the fixture inventories");
    let extraction = source
        .extract(&dir.path().join("out"), "operator@example.test")
        .expect("the fixture extracts");
    // what the caller is handed is what landed on disk
    let written =
        std::fs::read_to_string(&extraction.sidecar_path).expect("the sidecar is written");
    assert_eq!(
        extraction.sidecar_path,
        dir.path().join("out").join(SIDECAR_FILE)
    );
    assert_eq!(
        Sidecar::from_json(&written).expect("the sidecar parses"),
        extraction.sidecar
    );
    Extracted {
        geopackage: extraction.geopackage_path.expect("a GeoPackage is written"),
        directory: extraction.directory,
        sidecar: extraction.sidecar,
        report,
        _dir: dir,
    }
}

/// The point of the log: a row of the report and its entry cannot give
/// different accounts of the same thing. Every item is answered for exactly
/// once, and an approximated item is logged with the report's own losses.
#[test]
fn the_log_answers_for_every_row_of_the_report() {
    let extracted = extract();
    let entries = &extracted.sidecar.log.entries;

    for item in &extracted.report.items {
        let matching: Vec<_> = entries
            .iter()
            .filter(|entry| {
                entry.location == item.location
                    && entry.kind == item.kind
                    && entry.detail == item.detail
            })
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "{} ({}) has {} log entries",
            item.location,
            item.kind,
            matching.len()
        );
        agrees(item, &matching[0].action);
    }
}

fn agrees(item: &Item, action: &Action) {
    match (&item.verdict, action) {
        (Verdict::Faithful { .. }, Action::Carried) => {}
        (Verdict::Faithful { .. }, Action::Skipped { reason }) => {
            assert!(
                !reason.is_empty(),
                "{} skipped without a reason",
                item.location
            )
        }
        (Verdict::Approximated { losses, .. }, Action::CarriedWithLoss { losses: logged }) => {
            let named: Vec<&str> = losses.iter().collect();
            assert_eq!(logged.len(), named.len(), "{}", item.location);
            for (a, b) in named.iter().zip(logged) {
                assert_eq!(a, b, "{}", item.location);
            }
        }
        (Verdict::Approximated { .. }, Action::Skipped { reason }) => {
            assert!(
                !reason.is_empty(),
                "{} skipped without a reason",
                item.location
            )
        }
        (Verdict::Unsupported { reason }, Action::Skipped { reason: logged })
        | (Verdict::NotApplicable { reason }, Action::Skipped { reason: logged }) => {
            assert_eq!(reason, logged, "{}", item.location)
        }
        (verdict, action) => panic!("{} logged {action:?} against {verdict:?}", item.location),
    }
}

/// The three losses that were checked against ptolemy's routes: they are in the
/// report, so they have to be in the log.
#[test]
fn the_log_names_the_losses_ptolemy_cannot_take() {
    let extracted = extract();
    let losses: Vec<&str> = extracted
        .sidecar
        .log
        .entries
        .iter()
        .filter_map(|entry| match &entry.action {
            Action::CarriedWithLoss { losses } => Some(losses),
            _ => None,
        })
        .flatten()
        .map(String::as_str)
        .collect();
    let all = losses.join("\n");

    assert!(all.contains("the class is composite"), "{all}");
    // a domain's description has a column the create route does not take
    assert!(all.contains("the description"), "{all}");
}

#[test]
fn every_user_table_becomes_a_dataset() {
    let extracted = extract();
    let names: Vec<&str> = extracted
        .sidecar
        .datasets
        .iter()
        .map(|plan| plan.dataset.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "wells",
            "pads",
            "pipes",
            "well_labels",
            "plots",
            "gauges",
            "stray_points",
            "inspections"
        ]
    );

    let wells = extracted.sidecar.dataset("wells").expect("wells");
    assert_eq!(wells.source_table, "wells");
    assert_eq!(wells.dataset.geometry_type, "point");
    assert_eq!(wells.dataset.srid, 4326);
    assert_eq!(wells.dataset.created_by, "operator@example.test");

    // a table with no geometry still needs one of ptolemy's eight names
    let inspections = extracted
        .sidecar
        .dataset("inspections")
        .expect("inspections");
    assert_eq!(inspections.dataset.geometry_type, "geometry");
}

/// A blob table is not a dataset. Its rows go to ptolemy's attachments, on the
/// features they belong to, and the log says which.
#[test]
fn an_attachment_table_is_carried_as_attachments_and_not_as_a_dataset() {
    let extracted = extract();
    assert!(extracted.sidecar.dataset("wells__ATTACH").is_none());
    assert!(extracted.sidecar.dataset("GDB_Items").is_none());

    let attachments = entry(&extracted, "wells__ATTACH");
    let Action::CarriedWithLoss { losses } = &attachments.action else {
        panic!("the fixture's one attachment is carried: {attachments:?}");
    };
    assert_eq!(
        attachments.destination.as_deref(),
        Some("attachments of wells__ATTACH")
    );
    // what ptolemy's attachment cannot hold has to be named
    assert!(
        losses.iter().any(|loss| loss.contains("REL_OBJECTID")),
        "{losses:?}"
    );
}

fn entry<'a>(extracted: &'a Extracted, location: &str) -> &'a verne_core::sidecar::LogEntry {
    extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.location == location)
        .unwrap_or_else(|| panic!("no log entry for {location}"))
}

#[test]
fn a_coded_domain_carries_its_codes_and_labels() {
    let extracted = extract();
    let wells = extracted.sidecar.dataset("wells").expect("wells");
    let coded = wells
        .domains
        .iter()
        .find(|domain| domain.name == "status_codes")
        .expect("status_codes");

    assert_eq!(coded.domain_type, "coded_value");
    assert_eq!(coded.field_type, "string");
    let values = coded.coded_values.as_ref().expect("coded values");
    assert_eq!(values[0]["code"], "A");
    assert_eq!(values[0]["name"], "Active");
    assert_eq!(values[1]["code"], "P");
    assert!(coded.range_min.is_none());
}

#[test]
fn a_range_domain_carries_both_bounds() {
    let extracted = extract();
    let wells = extracted.sidecar.dataset("wells").expect("wells");
    let range = wells
        .domains
        .iter()
        .find(|domain| domain.name == "depth_range")
        .expect("depth_range");

    assert_eq!(range.domain_type, "range");
    assert_eq!(range.field_type, "integer");
    assert_eq!(range.range_min, Some(0.0));
    assert_eq!(range.range_max, Some(5000.0));
    assert!(range.coded_values.is_none());
}

/// A geodatabase holds one domain for the whole workspace and ptolemy holds one
/// per dataset, so a domain two tables use is written twice and the log says
/// the two copies have come apart.
#[test]
fn a_shared_domain_is_copied_into_every_dataset_that_uses_it() {
    let extracted = extract();
    for dataset in ["wells", "inspections"] {
        let plan = extracted.sidecar.dataset(dataset).expect(dataset);
        assert!(
            plan.domains.iter().any(|d| d.name == "status_codes"),
            "{dataset} has no status_codes: {:?}",
            plan.domains
        );
    }

    let duplication = extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.detail.contains("copied into"))
        .expect("the duplication is logged");
    let Action::CarriedWithLoss { losses } = &duplication.action else {
        panic!("copying a domain is a loss: {duplication:?}");
    };
    assert!(
        losses[0].contains("no longer changes the others"),
        "{losses:?}"
    );
}

/// A domain only reaches the datasets that name it, so a dataset that binds
/// none gets none rather than a copy of the workspace's whole list.
#[test]
fn a_dataset_that_binds_no_domain_gets_none() {
    let extracted = extract();
    for dataset in ["pads", "well_labels"] {
        let plan = extracted.sidecar.dataset(dataset).expect(dataset);
        assert!(plan.domains.is_empty(), "{dataset}: {:?}", plan.domains);
        assert!(plan.subtypes.is_empty(), "{dataset}: {:?}", plan.subtypes);
    }
    let inspections = extracted
        .sidecar
        .dataset("inspections")
        .expect("inspections");
    let names: Vec<&str> = inspections
        .domains
        .iter()
        .map(|domain| domain.name.as_str())
        .collect();
    assert_eq!(names, ["status_codes"]);
}

#[test]
fn subtypes_carry_their_codes_defaults_and_domain_names() {
    let extracted = extract();
    let wells = extracted.sidecar.dataset("wells").expect("wells");
    assert_eq!(wells.subtypes.len(), 2);

    let active = &wells.subtypes[0];
    assert_eq!(active.subtype_field, "well_type");
    assert_eq!(active.name, "Active well");
    assert_eq!(active.code, 1);
    assert!(active.is_default);
    assert_eq!(active.default_values["depth"], 100);
    // the domain is named, not identified: no id exists until the load runs
    assert_eq!(active.domain_assignments["depth"], "depth_range");

    let plugged = &wells.subtypes[1];
    assert_eq!(plugged.code, 2);
    assert!(!plugged.is_default);
    assert!(plugged.domain_assignments.is_empty());
}

#[test]
fn a_relationship_class_names_two_datasets_and_the_key_between_them() {
    let extracted = extract();
    assert_eq!(extracted.sidecar.relationships.len(), 1);
    let class = &extracted.sidecar.relationships[0];

    assert_eq!(class.name, "wells_inspections");
    assert_eq!(class.origin_dataset, "wells");
    assert_eq!(class.destination_dataset, "inspections");
    assert_eq!(class.origin_primary_key, "OBJECTID");
    // the field on the destination side holding the origin's key
    assert_eq!(class.origin_foreign_key, "well_id");
    assert_eq!(class.mapping, None);
    assert_eq!(class.cardinality, "one_to_many");
    assert_eq!(class.forward_label, "has inspections");
    assert_eq!(class.backward_label, "inspected well");
    // the fixture writes this one as composite, and the flag goes to ptolemy
    assert!(class.is_composite);
}

fn properties(
    extracted: &Extracted,
    table: &str,
) -> Vec<serde_json::Map<String, serde_json::Value>> {
    let relative = extracted.sidecar.dataset(table).unwrap().features.clone();
    std::fs::read_to_string(extracted.directory.join(relative.unwrap()))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<verne_core::NewFeature>(line).unwrap())
        .map(|feature| feature.properties)
        .collect()
}

#[test]
fn the_row_id_is_an_attribute_only_where_a_class_is_keyed_on_it() {
    let extracted = extract();
    assert_eq!(properties(&extracted, "wells")[0]["OBJECTID"], 1);
    for plan in &extracted.sidecar.datasets {
        let row_id = plan
            .schema
            .fields
            .iter()
            .find(|field| field.name == "OBJECTID");
        assert_eq!(row_id.is_some(), plan.source_table == "wells");
        if let Some(row_id) = row_id {
            assert_eq!(row_id.field_type, "integer");
            assert!(!row_id.required);
        }
    }
    assert!(
        properties(&extracted, "pads")
            .iter()
            .all(|row| !row.contains_key("OBJECTID"))
    );
}

#[test]
fn a_many_to_many_class_names_its_mapping_table_and_that_tables_keys() {
    let extracted = extract_with(&["--many-to-many"]);
    let class = extracted
        .sidecar
        .relationships
        .iter()
        .find(|class| class.name == "wells_crews")
        .unwrap();
    assert_eq!(class.cardinality, "many_to_many");
    assert_eq!(class.origin_primary_key, "OBJECTID");
    assert_eq!(class.origin_foreign_key, "well_ref");
    assert_eq!(
        class.mapping,
        Some(NewRelationshipMapping {
            dataset: "wells_crews".into(),
            destination_primary_key: "crew_code".into(),
            destination_foreign_key: "crew_ref".into(),
        })
    );
    let pair = &properties(&extracted, "wells_crews")[0];
    assert_eq!(
        pair["well_ref"],
        properties(&extracted, "wells")[0]["OBJECTID"]
    );
    assert_eq!(
        pair["crew_ref"],
        properties(&extracted, "crews")[0]["crew_code"]
    );
}

/// An attachment relationship is not a class in ptolemy, and attachments are
/// not extracted at all.
#[test]
fn an_attachment_relationship_is_not_a_relationship_class() {
    let extracted = extract();
    assert!(
        !extracted
            .sidecar
            .relationships
            .iter()
            .any(|class| class.name == "wells_attach"),
        "{:?}",
        extracted.sidecar.relationships
    );
}

#[test]
fn the_log_records_who_ran_it_and_when() {
    let extracted = extract();
    let log = &extracted.sidecar.log;
    assert_eq!(log.operator, "operator@example.test");
    // RFC 3339, UTC
    assert!(log.extracted_at.ends_with('Z'), "{}", log.extracted_at);
    assert!(log.extracted_at.len() >= 20, "{}", log.extracted_at);
    assert!(log.counts().total >= extracted.report.items.len());
    assert!(log.counts().skipped > 0, "{}", log.counts().sentence());
}

// ─── The GeoPackage ─────────────────────────────────────────────────

#[test]
fn every_dataset_names_the_layer_its_features_went_to() {
    let extracted = extract();
    assert_eq!(
        extracted.sidecar.geopackage.as_deref(),
        Some("features.gpkg")
    );
    for plan in &extracted.sidecar.datasets {
        assert_eq!(
            plan.layer.as_deref(),
            Some(plan.source_table.as_str()),
            "{} names no layer",
            plan.source_table
        );
    }
}

#[test]
fn the_geopackage_holds_one_layer_per_dataset() {
    let extracted = extract();
    let names: Vec<String> = geopackage(&extracted)
        .prepare("SELECT table_name FROM gpkg_contents")
        .expect("gpkg_contents")
        .query_map([], |row| row.get(0))
        .expect("the tables")
        .collect::<Result<_, _>>()
        .expect("every name");
    let count = names.len();
    // a GeoPackage lists its layers in its own order, spatial ones first, so
    // this is a set and not a sequence
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            "gauges",
            "inspections",
            "pads",
            "pipes",
            "plots",
            "stray_points",
            "well_labels",
            "wells"
        ]
    );
    // the system and attachment tables were not asked for
    assert_eq!(count, 8);
}

/// OBJECTID is the geodatabase's feature id rather than a field, and a
/// relationship class is keyed on it, so it has to survive as the GeoPackage's
/// own feature id and not as a number the writer invented.
#[test]
fn the_features_keep_the_ids_a_relationship_is_keyed_on() {
    let extracted = extract();
    let written = geopackage(&extracted);
    let count: i64 = written
        .query_row("SELECT count(*) FROM wells", [], |row| row.get(0))
        .expect("wells");
    let (fid, name): (i64, String) = written
        .query_row(
            "SELECT rowid, well_name FROM wells ORDER BY rowid LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("one well");

    assert_eq!(count, 1);
    assert_eq!(fid, 1);
    assert_eq!(name, "Alpha");
    point(&first_geometry(&extracted, "wells"));
}

/// The report's losses are losses at ptolemy. The GeoPackage keeps more than
/// that, and the log has to be about the file that was written and not about
/// what will happen to it later.
#[test]
fn the_log_reports_the_geopackage_separately_from_the_dataset() {
    let extracted = extract();
    let rows: Vec<_> = extracted
        .sidecar
        .log
        .entries
        .iter()
        .filter(|entry| {
            entry
                .destination
                .as_deref()
                .is_some_and(|to| to.starts_with("features.gpkg"))
        })
        .collect();
    assert_eq!(rows.len(), 8, "one per dataset: {rows:#?}");

    let wells = rows
        .iter()
        .find(|entry| entry.location == "wells")
        .expect("wells");
    assert_eq!(wells.detail, "1 feature");
    let Action::CarriedWithLoss { losses } = &wells.action else {
        panic!("the fid story is a loss: {wells:?}");
    };
    assert!(losses.iter().any(|l| l.contains("OBJECTID")), "{losses:?}");
    // no field was dropped and no layer renamed, so nothing claims either
    assert!(
        !losses.iter().any(|l| l.contains("not in the layer")),
        "{losses:?}"
    );
    assert!(
        !losses.iter().any(|l| l.contains("could not use")),
        "{losses:?}"
    );
}

/// Several threads extracting at once, each writing its own GeoPackage.
#[test]
fn many_threads_can_extract_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let geodatabase = fixture(dir.path());
    let out = dir.path().join("concurrent");

    let extracted: Vec<usize> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let geodatabase = geodatabase.clone();
                let out = out.join(n.to_string());
                scope.spawn(move || {
                    let source = GdbSource::open(&geodatabase).expect("the fixture opens");
                    let extraction = source
                        .extract(&out, "operator@example.test")
                        .expect("the fixture extracts");
                    extraction.sidecar.datasets.len()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("no thread panicked"))
            .collect()
    });

    assert_eq!(extracted, vec![8; 8]);
}

// ─── The dataset schema ─────────────────────────────────────────────

#[test]
fn every_column_reaches_the_schema_with_its_type() {
    let extracted = extract();
    let wells = extracted.sidecar.dataset("wells").expect("wells");
    let named: Vec<(&str, &str)> = wells
        .schema
        .fields
        .iter()
        .map(|field| (field.name.as_str(), field.field_type.as_str()))
        .collect();

    assert_eq!(
        named,
        [
            ("well_name", "string"),
            ("depth", "integer"),
            ("status", "string"),
            // ptolemy has no field type for bytes
            ("logo", "string"),
            ("well_type", "integer"),
            ("drilled", "date"),
            // the row id, because wells_inspections is keyed on it
            ("OBJECTID", "integer"),
        ]
    );
    // the fixture's columns all take a null, so ptolemy is asked for nothing
    // the geodatabase did not ask for either
    assert!(wells.schema.fields.iter().all(|field| !field.required));
}

/// The whole point: the label a reader knows the column by now has somewhere to
/// go, and a column that never had one does not gain an empty label.
#[test]
fn a_field_alias_is_carried_onto_the_schema() {
    let extracted = extract();
    let wells = extracted.sidecar.dataset("wells").expect("wells");

    let name = &wells.schema.fields[0];
    assert_eq!(name.name, "well_name");
    assert_eq!(name.alias.as_deref(), Some("Well name"));
    assert!(
        wells.schema.fields[1..]
            .iter()
            .all(|field| field.alias.is_none()),
        "{:?}",
        wells.schema.fields
    );
}

#[test]
fn a_table_with_no_columns_gets_an_empty_schema() {
    let extracted = extract();
    let pads = extracted.sidecar.dataset("pads").expect("pads");
    assert!(pads.schema.is_empty(), "{:?}", pads.schema);
}

/// A type ptolemy cannot name exactly is an approximation, and both the report
/// and the log have to say which column and which type.
#[test]
fn a_column_type_ptolemy_cannot_name_is_a_loss_in_both() {
    let extracted = extract();

    let wells = only(
        &extracted.report.items,
        ItemKind::FeatureCollection,
        "wells",
    );
    let shortfall = wells.verdict.shortfall();
    assert!(shortfall.contains("logo (Binary)"), "{shortfall}");
    assert!(
        shortfall.contains("string, integer, float, boolean, array, object and date"),
        "{shortfall}"
    );

    let note = extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.detail.contains("nearest type ptolemy has"))
        .expect("the log records the approximation");
    assert_eq!(note.destination.as_deref(), Some("schema of wells"));
    let Action::CarriedWithLoss { losses } = &note.action else {
        panic!("an approximated type is a loss: {note:?}");
    };
    assert!(losses[0].contains("Binary column"), "{losses:?}");
}

/// The alias reaches ptolemy now, so the report must stop saying it merely
/// could be, and must not overclaim either: nothing displays it.
#[test]
fn the_report_says_an_alias_is_stored_but_never_shown() {
    let extracted = extract();
    let wells = only(
        &extracted.report.items,
        ItemKind::FeatureCollection,
        "wells",
    );
    let shortfall = wells.verdict.shortfall();

    assert!(shortfall.contains("well_name \"Well name\""), "{shortfall}");
    assert!(shortfall.contains("reach ptolemy"), "{shortfall}");
    assert!(shortfall.contains("never shown"), "{shortfall}");
    // the old claim, which was wrong: an extra JSON key was silently dropped
    assert!(!shortfall.contains("free-form JSON"), "{shortfall}");
}

fn only<'a>(items: &'a [Item], kind: ItemKind, location: &str) -> &'a Item {
    items
        .iter()
        .find(|item| item.kind == kind && item.location == location)
        .unwrap_or_else(|| panic!("no {kind} row for {location}"))
}

// ─── The features and the attachments ───────────────────────────────

fn features(extracted: &Extracted, dataset: &str) -> Vec<serde_json::Value> {
    let plan = extracted
        .sidecar
        .dataset(dataset)
        .unwrap_or_else(|| panic!("no plan for {dataset}"));
    let named = plan
        .features
        .as_deref()
        .unwrap_or_else(|| panic!("{dataset} names no feature file"));
    let text = std::fs::read_to_string(extracted.directory.join(named))
        .unwrap_or_else(|_| panic!("{named} is written"));
    text.lines()
        .map(|line| serde_json::from_str(line).expect("every line is one operation"))
        .collect()
}

/// The whole reason the features are written a second time: the loader reads
/// no GeoPackage, so what it gets is a file of ptolemy's own insert operations.
#[test]
fn every_dataset_names_a_file_of_insert_operations() {
    let extracted = extract();
    for plan in &extracted.sidecar.datasets {
        // stray_points has no spatial reference, so nothing of it can be sent
        let expected = (plan.source_table != "stray_points")
            .then(|| format!("features/{}.ndjson", plan.source_table));
        assert_eq!(
            plan.features, expected,
            "{} names the wrong feature file",
            plan.source_table
        );
    }

    let wells = features(&extracted, "wells");
    assert_eq!(wells.len(), 1);
    assert_eq!(wells[0]["type"], "insert");
    assert_eq!(
        wells[0]["geometry_wkb_hex"],
        "0101000000000000000000f03f0000000000000040"
    );
    assert_eq!(wells[0]["properties"]["well_name"], "Alpha");
    assert_eq!(wells[0]["properties"]["depth"], 120);
    // ptolemy's properties are JSON and the schema declares the blob column a
    // string, so a value for it would arrive as something it is not
    assert!(wells[0]["properties"].get("logo").is_none(), "{wells:?}");
    assert_eq!(wells[0]["properties"]["drilled"], "2024-05-01T10:20:30Z");
}

/// A row from a table with no geometry: ptolemy's insert takes a geometry and
/// reads a null one as a deletion, so it gets an empty geometry collection.
#[test]
fn a_row_with_no_geometry_carries_an_empty_geometry_collection() {
    let extracted = extract();
    let empty = extracted
        .sidecar
        .dataset("inspections")
        .expect("inspections");
    assert!(empty.features.is_some());

    // the fixture's table is empty, so the convention is stated in the report
    // rather than shown in a row
    let inspections = only(
        &extracted.report.items,
        ItemKind::FeatureCollection,
        "inspections",
    );
    assert!(
        inspections
            .verdict
            .shortfall()
            .contains("empty geometry collection"),
        "{}",
        inspections.verdict.shortfall()
    );
}

/// An attachment names the feature it belongs to by the id the extraction
/// minted for it, which is the whole point of minting them here.
#[test]
fn an_attachment_names_a_feature_the_extraction_wrote() {
    let extracted = extract();
    assert_eq!(extracted.sidecar.attachments.len(), 1);
    // a geodatabase is extracted whole, so every attachment in one is an upload
    let AttachmentOp::Add(attachment) = &extracted.sidecar.attachments[0] else {
        panic!("{:#?}", extracted.sidecar.attachments);
    };

    assert_eq!(attachment.dataset, "wells");
    assert_eq!(attachment.name, "photo.png");
    assert_eq!(attachment.content_type.as_deref(), Some("image/png"));
    assert_eq!(attachment.created_by, "operator@example.test");
    // the columns ptolemy has no field for are kept in the metadata
    assert_eq!(attachment.metadata["REL_OBJECTID"], "1");
    assert_eq!(attachment.metadata["source_table"], "wells__ATTACH");

    let wells = features(&extracted, "wells");
    assert_eq!(attachment.feature_id, wells[0]["feature_id"]);

    // the bytes are a file beside the sidecar, never inside it
    let bytes = std::fs::read(extracted.directory.join(&attachment.file)).expect("the blob");
    assert_eq!(bytes, [0x89, 0x50, 0x4e, 0x47]);
    let sidecar = std::fs::read_to_string(extracted.directory.join(SIDECAR_FILE)).expect("read");
    assert!(!sidecar.contains("iVBOR"), "the blob is not in the sidecar");
}

/// A blob table nothing points at is skipped and said to be skipped. Attaching
/// it to whatever the name suggests would put files on the wrong features,
/// which is worse than not carrying them.
#[test]
fn an_orphan_attachment_table_is_skipped_with_the_reason() {
    let extracted = extract();
    assert!(
        extracted.sidecar.attachments.iter().all(
            |held| matches!(held, AttachmentOp::Add(held) if held.file.contains("wells__ATTACH"))
        ),
        "{:?}",
        extracted.sidecar.attachments
    );

    let orphan = entry(&extracted, "pads__ATTACH");
    let Action::Skipped { reason } = &orphan.action else {
        panic!("nothing says which class these belong to: {orphan:?}");
    };
    assert!(reason.contains("will not guess"), "{reason}");
    assert!(orphan.destination.is_none(), "{orphan:?}");
}

// ─── Getting to the one reference ptolemy stores ────────────────────

/// The longitude and latitude out of a point's hex WKB, little endian.
fn geopackage(extracted: &Extracted) -> rusqlite::Connection {
    rusqlite::Connection::open(&extracted.geopackage).expect("the GeoPackage opens")
}

fn first_geometry(extracted: &Extracted, table: &str) -> String {
    let written = geopackage(extracted);
    let column: String = written
        .query_row(
            "SELECT column_name FROM gpkg_geometry_columns WHERE table_name = ?1",
            [table],
            |row| row.get(0),
        )
        .expect("a geometry column");
    let blob: Vec<u8> = written
        .query_row(
            &format!("SELECT \"{column}\" FROM \"{table}\" ORDER BY rowid LIMIT 1"),
            [],
            |row| row.get(0),
        )
        .expect("one feature");
    // geopackage geometry: an 8 byte header, then an envelope whose size bits 1 to 3 of the flags give, then wkb
    let envelope = [0, 32, 48, 48, 64][usize::from((blob[3] >> 1) & 7)];
    blob[8 + envelope..]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn point(hex: &str) -> (f64, f64) {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
        .collect();
    assert_eq!(bytes[0], 1, "little endian");
    assert_eq!(bytes[1], 1, "a point");
    let at =
        |start: usize| f64::from_le_bytes(bytes[start..start + 8].try_into().expect("8 bytes"));
    (at(5), at(13))
}

/// The case that was catastrophic and had no cover: a projected class.
///
/// ptolemy reads every geometry it is committed as EPSG:4326, so a class in
/// metres sent unchanged has its eastings read as degrees of longitude, which
/// is not an error of a metre or two but a coordinate with no meaning. The
/// fixture's `plots` is NAD83 / UTM zone 19N and its one point sits on the
/// zone's central meridian, 500000 easting, which is 69 degrees west.
#[test]
fn a_projected_class_reaches_ptolemy_in_degrees_and_not_in_metres() {
    let extracted = extract();
    let plots = features(&extracted, "plots");
    assert_eq!(plots.len(), 1);

    let (longitude, latitude) = point(
        plots[0]["geometry_wkb_hex"]
            .as_str()
            .expect("a hex geometry"),
    );

    // the easting and northing as they stand would be these, and they are what
    // used to be sent
    assert!(
        !(400_000.0..600_000.0).contains(&longitude),
        "the easting was committed as a longitude: {longitude}"
    );
    assert!((-69.01..-68.99).contains(&longitude), "{longitude}");
    assert!((46.4..46.6).contains(&latitude), "{latitude}");

    // and the GeoPackage keeps the class as it was, so the two outputs differ
    // on purpose
    let (easting, northing) = point(&first_geometry(&extracted, "plots"));
    assert_eq!(easting, 500_000.0);
    assert_eq!(northing, 5_150_000.0);
}

fn point_z(hex: &str) -> (f64, f64, f64) {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
        .collect();
    assert_eq!(bytes[0], 1, "little endian");
    assert_eq!(
        u32::from_le_bytes(bytes[1..5].try_into().expect("4 bytes")),
        1001,
        "a point with z"
    );
    let at =
        |start: usize| f64::from_le_bytes(bytes[start..start + 8].try_into().expect("8 bytes"));
    (at(5), at(13), at(21))
}

/// The compound class carries its original with the reference's full WKT
/// definition, since no single EPSG code names NAD83 + NAVD88 height, and the
/// log says that is how it went.
#[test]
fn a_compound_class_carries_its_original_with_its_wkt() {
    let extracted = extract();
    let gauges = features(&extracted, "gauges");
    assert_eq!(gauges.len(), 1);

    let gauge = gauges[0].as_object().expect("an object");
    assert!(!gauge.contains_key("native_srid"), "{gauge:?}");
    let wkt = gauges[0]["native_crs_wkt"]
        .as_str()
        .expect("the definition");
    assert!(wkt.contains("COMPOUNDCRS"), "{wkt}");
    assert!(wkt.contains("NAVD88"), "{wkt}");

    // the original, untouched to the last bit, z included. The expectation is
    // read back off the GeoPackage rather than written as a literal: the
    // geodatabase snaps coordinates to its own precision grid on write, so
    // what the source holds is not exactly what the fixture asked for, and
    // faithful means matching the source, not the wish
    let original = gauges[0]["native_geometry_wkb_hex"]
        .as_str()
        .expect("the original geometry");
    let kept = point_z(&first_geometry(&extracted, "gauges"));
    assert_eq!(point_z(original), kept);

    // nothing here compares the working copy to the original: PROJ picks the
    // NAD83 to WGS 84 operation per environment and one candidate is the null
    // transformation, under which identical bytes are correct. that the
    // transform path really runs is the plots test, where UTM metres to
    // degrees cannot be an identity

    let written = extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.destination.as_deref() == Some("features/gauges.ndjson"))
        .expect("the gauges file is logged");
    let Action::CarriedWithLoss { losses } = &written.action else {
        panic!("a transformation is a loss: {written:?}");
    };
    assert!(
        losses
            .iter()
            .any(|loss| loss.contains("full WKT definition")),
        "{losses:?}"
    );
}

/// A transformed feature carries its untouched original beside the working
/// copy, so ptolemy can keep the coordinates as recorded and not only the
/// recomputed ones.
#[test]
fn a_projected_class_carries_its_original_coordinates_and_code() {
    let extracted = extract();
    let plots = features(&extracted, "plots");
    assert_eq!(plots.len(), 1);

    assert_eq!(plots[0]["native_srid"], 26919, "{}", plots[0]);
    let (easting, northing) = point(
        plots[0]["native_geometry_wkb_hex"]
            .as_str()
            .expect("the original geometry"),
    );
    // exactly, not approximately: the original is exported without a transform
    assert_eq!(easting, 500_000.0);
    assert_eq!(northing, 5_150_000.0);

    // a class already in 4326 has no distinct original, and absent keys are
    // how the loader leaves ptolemy's columns NULL
    let wells = features(&extracted, "wells");
    let well = wells[0].as_object().expect("an object");
    assert!(!well.contains_key("native_geometry_wkb_hex"), "{:?}", well);
    assert!(!well.contains_key("native_srid"), "{:?}", well);
}

/// The report and the log have to say the two outputs differ, because a reader
/// who takes the GeoPackage and the ptolemy dataset for copies of each other
/// is wrong about both.
#[test]
fn the_log_says_which_output_holds_which_coordinates() {
    let extracted = extract();

    let plots = only(
        &extracted.report.items,
        ItemKind::FeatureCollection,
        "plots",
    );
    let shortfall = plots.verdict.shortfall();
    assert!(shortfall.contains("EPSG:26919"), "{shortfall}");
    assert!(shortfall.contains("transformed out of"), "{shortfall}");

    let written = extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.destination.as_deref() == Some("features/plots.ndjson"))
        .expect("the feature file is logged");
    let Action::CarriedWithLoss { losses } = &written.action else {
        panic!("a transformation is a loss: {written:?}");
    };
    assert!(
        losses
            .iter()
            .any(|loss| loss.contains("features.gpkg keeps the whole class in")),
        "{losses:?}"
    );

    // a class already in 4326 is transformed out of nothing and says nothing
    let wells = only(
        &extracted.report.items,
        ItemKind::FeatureCollection,
        "wells",
    );
    assert!(
        !wells.verdict.shortfall().contains("transformed out of"),
        "{}",
        wells.verdict.shortfall()
    );
}

/// A class with no spatial reference cannot be transformed, and unknown
/// coordinates committed as degrees are worse than none: it is skipped, and
/// both the report and the log say so.
#[test]
fn a_class_with_no_spatial_reference_is_not_sent_at_all() {
    let extracted = extract();
    let stray = extracted
        .sidecar
        .dataset("stray_points")
        .expect("stray_points is still a dataset");
    assert!(stray.features.is_none(), "{:?}", stray.features);
    // the dataset, its schema and its layer are all still there: only the
    // features are refused
    assert_eq!(stray.layer.as_deref(), Some("stray_points"));
    assert_eq!(stray.schema.fields.len(), 1);

    let item = only(
        &extracted.report.items,
        ItemKind::FeatureCollection,
        "stray_points",
    );
    assert!(
        item.verdict
            .shortfall()
            .contains("names no spatial reference"),
        "{}",
        item.verdict.shortfall()
    );

    let skipped = extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.location == "stray_points" && entry.detail == "0 features")
        .expect("the refusal is logged");
    let Action::Skipped { reason } = &skipped.action else {
        panic!("nothing was written: {skipped:?}");
    };
    assert!(reason.contains("nothing to transform out of"), "{reason}");
    assert!(skipped.destination.is_none(), "{skipped:?}");
}

/// Every dataset says 4326, because that is what its geometry is once it gets
/// there. Saying the source's code instead would have the dataset describe
/// coordinates it does not hold.
#[test]
fn every_dataset_declares_the_reference_its_geometry_arrives_in() {
    let extracted = extract();
    for plan in &extracted.sidecar.datasets {
        assert_eq!(plan.dataset.srid, 4326, "{}", plan.source_table);
    }
}

// ─── Rules ──────────────────────────────────────────────────────────

fn rule<'a>(extracted: &'a Extracted, name: &str) -> &'a NewAttributeRule {
    extracted
        .sidecar
        .dataset("wells")
        .expect("wells")
        .attribute_rules
        .iter()
        .find(|rule| rule.name == name)
        .unwrap_or_else(|| panic!("{name} is not carried"))
}

#[test]
fn attribute_rules_reach_the_sidecar_as_ptolemy_takes_them() {
    let extracted = extract();
    let limit = rule(&extracted, "Depth limit");
    assert_eq!(
        limit.expression,
        "// name & depth\nvar name = $feature.well_name;\nif ($feature.depth < 100000   && name != 'Dry & \"<empty>\"') {\n    return true;\n}\nreturn { \"errorMessage\": \"refused: \" + name };\n"
    );
    assert_eq!(limit.rule_type, AttributeRuleType::Constraint);
    assert_eq!(limit.trigger_event, "insert,update");
    assert_eq!(limit.error_number, Some(1001));
    assert_eq!(limit.error_message.as_deref(), Some("too deep & <dry>"));
    assert_eq!(limit.execution_order, 2);
    assert_eq!(limit.subtype_codes, None);
    assert!(!limit.batch);

    let review = rule(&extracted, "Depth review");
    assert_eq!(review.rule_type, AttributeRuleType::Validation);
    assert_eq!((review.trigger_event.as_str(), review.batch), ("", true));
    assert_eq!(review.severity, Some(2));

    let names = rule(&extracted, "Upper names");
    assert_eq!(names.rule_type, AttributeRuleType::Calculation);
    assert_eq!(names.field_name.as_deref(), Some("well_name"));
    assert_eq!((names.trigger_event.as_str(), names.batch), ("", true));

    let pads = rule(&extracted, "Pads around");
    assert_eq!(pads.subtype_codes, Some(vec![1]));
    assert_eq!(pads.trigger_event, "insert");
    assert!(!rule(&extracted, "Switched off").enabled);
    assert!(rule(&extracted, "Inspection count").enabled);

    let wells = extracted.sidecar.dataset("wells").expect("wells");
    for refused in ["Next number", "Unreadable", "Photo count"] {
        assert!(
            !wells
                .attribute_rules
                .iter()
                .any(|rule| rule.name == refused),
            "{refused} is carried"
        );
    }
}

#[test]
fn a_dataset_has_the_catalogue_id_a_rule_names_it_by() {
    let extracted = extract();
    let pads = extracted.sidecar.dataset("pads").expect("pads");
    let id = pads.dataset.source_catalog_id.as_deref().expect("an id");
    assert!(id.starts_with('{'), "{id}");
    assert!(
        rule(&extracted, "Pads around").expression.contains(id),
        "{id}"
    );
}

#[test]
fn a_dataset_names_the_reference_its_originals_are_in() {
    let extracted = extract();
    let reference = |name: &str| {
        let dataset = &extracted.sidecar.dataset(name).expect(name).dataset;
        (dataset.native_srid, dataset.native_crs_wkt.is_some())
    };
    assert_eq!(reference("wells"), (None, false));
    assert_eq!(reference("plots"), (Some(26919), false));
    assert_eq!(reference("gauges"), (None, true));
}

#[test]
fn a_column_names_the_domain_bound_to_it() {
    let extracted = extract();
    let wells = extracted.sidecar.dataset("wells").expect("wells");
    let bound: Vec<(&str, &str)> = wells
        .schema
        .fields
        .iter()
        .filter_map(|field| Some((field.name.as_str(), field.domain.as_deref()?)))
        .collect();
    assert_eq!(
        bound,
        [("depth", "depth_range"), ("status", "status_codes")]
    );
}

#[test]
fn only_topology_rules_over_clean_data_reach_the_sidecar() {
    let extracted = extract();
    let rules = &extracted.sidecar.topology_rules;
    let kinds: Vec<TopologyRuleKind> = rules.iter().map(|rule| rule.rule).collect();
    assert_eq!(
        kinds,
        [
            TopologyRuleKind::PolygonsMustNotOverlap,
            TopologyRuleKind::LineEndpointsMustBeCoveredBy
        ]
    );

    assert_eq!(rules[0].topology, "Water_Topology");
    assert_eq!(rules[0].dataset, "pads");
    assert_eq!(rules[0].covering_dataset, None);
    assert_eq!(rules[0].tolerance, 0.001);
    assert_eq!(rules[0].tolerance_srid, Some(4326));
    assert_eq!(rules[1].dataset, "pipes");
    assert_eq!(rules[1].covering_dataset.as_deref(), Some("wells"));

    let topology = extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.detail.starts_with("topology over"))
        .expect("the topology is logged");
    assert_eq!(
        topology.destination.as_deref(),
        Some("topology rules of Water_Topology")
    );
}

#[test]
fn rows_that_keep_every_rule_break_none() {
    let extracted = extract();
    assert_eq!(extracted.sidecar.breaking_rows, []);
}

#[test]
fn a_row_that_breaks_a_domain_or_a_constraint_is_listed_and_kept() {
    let extracted = extract_with(&["--breaking-rows"]);
    let wells = features(&extracted, "wells");
    assert_eq!(wells.len(), 3);

    let rows = &extracted.sidecar.breaking_rows;
    let named: Vec<(&str, &str, Option<i64>, &str)> = rows
        .iter()
        .map(|row| {
            (
                row.dataset.as_str(),
                row.rule.as_str(),
                row.object_id,
                row.message.as_str(),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            (
                "wells",
                "domain of depth",
                Some(2),
                "field 'depth' value 9000 is not in domain 'depth_range'"
            ),
            (
                "wells",
                "Depth limit",
                Some(3),
                "refused: Dry & \"<empty>\""
            ),
        ]
    );
    assert_eq!(rows[0].feature_id, wells[1]["feature_id"]);
    assert_eq!(rows[1].feature_id, wells[2]["feature_id"]);

    let logged = extracted
        .sidecar
        .log
        .entries
        .iter()
        .find(|entry| entry.detail == "1 row breaking \"Depth limit\"")
        .expect("the broken rule is logged");
    let Action::Skipped { reason } = &logged.action else {
        panic!("ptolemy refuses the row: {logged:?}");
    };
    assert!(reason.contains("object id 3"), "{reason}");
}

#[test]
fn a_rule_that_needs_postgis_is_logged_as_not_checked() {
    let extracted = extract_with(&["--breaking-rows"]);
    let unchecked: Vec<&str> = extracted
        .sidecar
        .log
        .entries
        .iter()
        .filter(|entry| entry.detail.starts_with("rows checked against"))
        .map(|entry| entry.detail.as_str())
        .collect();
    assert_eq!(
        unchecked,
        ["rows checked against attribute rule \"Large buffer\""]
    );
    assert!(rule(&extracted, "Large buffer").enabled);
}

#[test]
fn a_parcel_fabrics_lines_keep_their_cogo_fields() {
    let extracted = extract_with(&["--parcel-fabric"]);
    let records = properties(&extracted, "ParcelFabric_Records");
    let lines = properties(&extracted, "Lot_Lines");
    assert_eq!(lines.len(), 2);

    assert_eq!(lines[0]["Direction"], 0.0);
    assert_eq!(lines[0]["Distance"], 100.04);
    for unused in ["Radius", "ArcLength", "Radius2"] {
        assert!(lines[0][unused].is_null(), "{unused}: {lines:?}");
    }
    assert_eq!(lines[1]["Direction"], 315.0);
    assert!(lines[1]["Distance"].is_null(), "{lines:?}");
    assert_eq!(lines[1]["Radius"], -50.02);
    assert_eq!(lines[1]["ArcLength"], 78.5712);
    for line in &lines {
        assert_eq!(line["IsCOGOGround"], 1);
        assert_eq!(line["Scale"], 0.9996);
        assert_eq!(line["CreatedByRecord"], records[0]["GlobalID"]);
    }
    let lot = &properties(&extracted, "Lot")[0];
    assert_eq!(lot["RetiredByRecord"], records[1]["GlobalID"]);

    let schema = &extracted.sidecar.dataset("Lot_Lines").unwrap().schema;
    for name in ["Direction", "Distance", "Radius", "ArcLength", "Radius2"] {
        let field = schema.fields.iter().find(|field| field.name == name);
        assert_eq!(field.unwrap().field_type, "float", "{name}");
    }

    let logged = entry(&extracted, "ParcelFabric");
    assert_eq!(
        logged.destination.as_deref(),
        Some("datasets Lot, Lot_Lines")
    );
}

fn geopackage_geometry(extracted: &Extracted, table: &str, object_id: i64) -> Vec<u8> {
    let blob: Vec<u8> = geopackage(extracted)
        .query_row(
            &format!("SELECT SHAPE FROM \"{table}\" WHERE OBJECTID = ?1"),
            [object_id],
            |row| row.get(0),
        )
        .expect("the row");
    // geopackage geometry: an 8 byte header, then an envelope whose size bits 1 to 3 of the flags give, then wkb
    blob[8 + [0, 32, 48, 48, 64][usize::from((blob[3] >> 1) & 7)]..].to_vec()
}

fn only_path(wkb_hex: &serde_json::Value, headers: &[u32]) -> Vec<(f64, f64)> {
    let hex = wkb_hex.as_str().expect("hex");
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    let mut rest = bytes.as_slice();
    for &type_code in headers {
        assert_eq!(rest[0], 1, "little endian");
        assert_eq!(rest[1..5], type_code.to_le_bytes());
        rest = &rest[5..];
        if type_code != 2 {
            assert_eq!(rest[..4], 1u32.to_le_bytes(), "one part");
            rest = &rest[4..];
        }
    }
    let count = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
    let numbers: Vec<f64> = rest[4..]
        .as_chunks::<8>()
        .0
        .iter()
        .map(|number| f64::from_le_bytes(*number))
        .collect();
    assert_eq!(numbers.len(), 2 * count);
    numbers
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[x, y]| (x, y))
        .collect()
}

#[test]
fn curves_reach_ptolemy_as_straight_segments_within_a_centimetre() {
    let extracted = extract_with(&["--parcel-fabric"]);
    assert_eq!(extracted.sidecar.breaking_rows, []);

    let lines = features(&extracted, "Lot_Lines");
    let straight = only_path(&lines[0]["native_geometry_wkb_hex"], &[5, 2]);
    let arc = only_path(&lines[1]["native_geometry_wkb_hex"], &[5, 2]);
    assert_eq!(arc[0], straight[1]);
    assert_eq!(arc[arc.len() - 1], (499_950.0, 5_150_150.0));
    let from_centre = |(x, y): (f64, f64)| (x - 499_950.0).hypot(y - 5_150_100.0);
    for chord in arc.windows(2) {
        let middle = (
            (chord[0].0 + chord[1].0) / 2.0,
            (chord[0].1 + chord[1].1) / 2.0,
        );
        assert!((from_centre(chord[1]) - 50.0).abs() < 1e-6, "{chord:?}");
        let offset = 50.0 - from_centre(middle);
        assert!((0.0..=0.01).contains(&offset), "{offset} at {middle:?}");
    }
    let working = only_path(&lines[1]["geometry_wkb_hex"], &[5, 2]);
    assert_eq!(working.len(), arc.len());

    let lots = features(&extracted, "Lot");
    let ring = only_path(&lots[1]["native_geometry_wkb_hex"], &[6, 3]);
    assert_eq!(ring[0], ring[ring.len() - 1]);
    // gdal writes an outer ring clockwise, so the lot has the line's arc in the other direction
    let backward: Vec<(f64, f64)> = arc.iter().rev().copied().collect();
    assert_eq!(ring[..arc.len()], backward);

    for table in ["Lot", "Lot_Lines"] {
        let logged = extracted.sidecar.log.entries.iter().any(|entry| {
            matches!(&entry.action, Action::CarriedWithLoss { losses }
            if entry.location == table && losses.iter().any(|loss| {
                loss.contains("the curves of 1 of the 2 rows") && loss.contains("1 cm")
            }))
        });
        assert!(logged, "{table}");
    }

    // iso wkb: 11 is a multicurve, 9 a compound curve and 8 a circular string
    let kept = geopackage_geometry(&extracted, "Lot_Lines", 2);
    assert_eq!(kept[1..5], 11u32.to_le_bytes());
    assert_eq!(kept[10..14], 9u32.to_le_bytes());
    assert_eq!(kept[19..23], 8u32.to_le_bytes());
    let kept = geopackage_geometry(&extracted, "Lot", 2);
    assert_eq!(kept[1..5], 12u32.to_le_bytes());
}
