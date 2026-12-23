//! What an extraction of the canned service writes to disk: the feature files,
//! the attachment blobs and the sidecar ptolemy is loaded from.

mod common;

use std::path::Path;

use common::{Fake, ROOT, added, logs_table, service_root, wells_drawing_info, wells_layer};
use serde_json::json;
use verne_arcgis::{ArcgisSource, Extraction};
use verne_core::{Action, ItemKind, NewFeature, NewRelationshipMapping};

const OPERATOR: &str = "verne-arcgis test";

/// The bytes the one attachment carries, a PNG signature and nothing more.
const BLOB: &[u8] = &[0x89, 0x50, 0x4e, 0x47];

/// A Date attribute as the service sends it, epoch milliseconds.
const DRILLED: i64 = 1743630690000;

fn param<'a>(params: &'a [(&str, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(held, _)| *held == name)
        .map(|(_, value)| value.as_str())
}

/// The point layer's `/query`: the count, then two pages, the second one
/// without the flag. Every page asserts what it was asked for, so a query the
/// adapter builds wrongly fails here rather than further down.
fn wells_pages(params: &[(&str, String)]) -> Vec<u8> {
    if param(params, "returnCountOnly").is_some() {
        return serde_json::to_vec(&json!({ "count": 3 })).expect("the count serialises");
    }
    // the second pass: the page's rows again by object id, untransformed, so
    // no outSR, and only the pairing key comes back as an attribute
    if let Some(oids) = param(params, "objectIds") {
        assert_eq!(param(params, "outSR"), None, "{params:?}");
        assert_eq!(param(params, "outFields"), Some("objectid"), "{params:?}");
        assert_eq!(param(params, "returnGeometry"), Some("true"), "{params:?}");
        let natives: Vec<serde_json::Value> = oids
            .split(',')
            .map(|oid| {
                let oid: i64 = oid.parse().expect("an object id");
                // web mercator metres, unmistakably not degrees
                json!({
                    "attributes": { "objectid": oid },
                    "geometry": { "x": 389600.0 + oid as f64, "y": 6540000.0 }
                })
            })
            .collect();
        return serde_json::to_vec(&json!({
            "objectIdFieldName": "objectid",
            "features": natives
        }))
        .expect("the native page serialises");
    }
    assert_eq!(param(params, "where"), Some("1=1"), "{params:?}");
    assert_eq!(param(params, "outFields"), Some("*"), "{params:?}");
    assert_eq!(param(params, "returnGeometry"), Some("true"), "{params:?}");
    assert_eq!(param(params, "outSR"), Some("4326"), "{params:?}");
    // the layer declares neither, so neither may be asked for
    assert_eq!(param(params, "returnZ"), None, "{params:?}");
    assert_eq!(param(params, "returnM"), None, "{params:?}");
    assert_eq!(
        param(params, "orderByFields"),
        Some("objectid"),
        "{params:?}"
    );
    assert_eq!(param(params, "resultRecordCount"), Some("2"), "{params:?}");

    let page = match param(params, "resultOffset") {
        Some("0") => json!({
            "objectIdFieldName": "objectid",
            "features": [
                {
                    "attributes": { "objectid": 1, "status": 1, "depth": 12.5, "drilled": DRILLED },
                    "geometry": { "x": 3.5, "y": 50.1 }
                },
                {
                    "attributes": { "objectid": 2, "status": 2, "depth": 30.0, "drilled": null },
                    "geometry": { "x": 3.6, "y": 50.2 }
                }
            ],
            "exceededTransferLimit": true
        }),
        Some("2") => json!({
            "objectIdFieldName": "objectid",
            "features": [{
                "attributes": { "objectid": 3, "status": 1, "depth": 40.0, "drilled": DRILLED },
                "geometry": { "x": 3.7, "y": 50.3 }
            }]
        }),
        other => panic!("the extraction asked for offset {other:?}"),
    };
    serde_json::to_vec(&page).expect("the page serialises")
}

/// The table's `/query`: one page, and no geometry asked for.
fn logs_pages(params: &[(&str, String)]) -> Vec<u8> {
    if param(params, "returnCountOnly").is_some() {
        return serde_json::to_vec(&json!({ "count": 2 })).expect("the count serialises");
    }
    assert_eq!(param(params, "returnGeometry"), Some("false"), "{params:?}");
    let page = json!({
        "objectIdFieldName": "objectid",
        "features": [
            { "attributes": { "objectid": 1, "well_id": 1, "note": "first" } },
            { "attributes": { "objectid": 2, "well_id": 1, "note": "second" } }
        ]
    });
    serde_json::to_vec(&page).expect("the page serialises")
}

/// The blob route, which takes no parameters at all: `f=json` on it would ask
/// the service to describe the attachment instead of handing it over.
fn blob(params: &[(&str, String)]) -> Vec<u8> {
    assert!(params.is_empty(), "the blob was asked for with {params:?}");
    BLOB.to_vec()
}

fn attachment_infos() -> serde_json::Value {
    json!({
        "attachmentInfos": [
            { "id": 1, "name": "pic.png", "contentType": "image/png", "size": 4 }
        ]
    })
}

/// The layer lists attachments one feature at a time.
fn fake() -> Fake {
    fake_with_wells(wells_layer())
}

fn fake_with_wells(wells: serde_json::Value) -> Fake {
    Fake::new()
        .json("", service_root())
        .json("/0", wells)
        .json("/1", logs_table())
        .answering("/0/query", wells_pages)
        .answering("/1/query", logs_pages)
        .json("/0/1/attachments", attachment_infos())
        .json("/0/2/attachments", json!({ "attachmentInfos": [] }))
        .json("/0/3/attachments", json!({ "attachmentInfos": [] }))
        .answering("/0/1/attachments/1", blob)
}

/// The same service with `supportsQueryAttachments`, so the whole layer is
/// listed in one request. One of the groups names an object id no feature was
/// written for, which is the case that has nothing to hang an attachment off.
fn fake_with_query_attachments() -> Fake {
    let mut layer = wells_layer();
    layer["advancedQueryCapabilities"]["supportsQueryAttachments"] = json!(true);
    Fake::new()
        .json("", service_root())
        .json("/0", layer)
        .json("/1", logs_table())
        .answering("/0/query", wells_pages)
        .answering("/1/query", logs_pages)
        .json(
            "/0/queryAttachments",
            json!({
                "attachmentGroups": [
                    {
                        "parentObjectId": 1,
                        "attachmentInfos": [
                            { "id": 1, "name": "pic.png", "contentType": "image/png", "size": 4 }
                        ]
                    },
                    {
                        "parentObjectId": 99,
                        "attachmentInfos": [
                            { "id": 7, "name": "stray.png", "contentType": "image/png" }
                        ]
                    }
                ]
            }),
        )
        .answering("/0/1/attachments/1", blob)
}

/// The tempdir comes back with the extraction: dropping it would take the files
/// the sidecar names with it.
fn run(fake: Fake) -> (Extraction, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("tempdir");
    let source = ArcgisSource::open_with(Box::new(fake), ROOT).expect("the fixture opens");
    let extraction = source
        .extract(directory.path(), OPERATOR)
        .expect("the extraction runs");
    (extraction, directory)
}

fn features(directory: &Path, relative: &str) -> Vec<NewFeature> {
    let text = std::fs::read_to_string(directory.join(relative))
        .unwrap_or_else(|error| panic!("reading {relative}: {error}"));
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{line}: {error}")))
        .collect()
}

#[test]
fn three_features_arrive_across_two_pages() {
    let fake = fake();
    let calls = fake.calls();
    let (extraction, directory) = run(fake);

    let plan = extraction
        .sidecar
        .dataset("Wells")
        .expect("a plan for the point layer");
    assert_eq!(plan.features.as_deref(), Some("features/Wells.ndjson"));
    assert_eq!(features(directory.path(), "features/Wells.ndjson").len(), 3);

    // the pages were asked for in order and only the second was needed
    let offsets: Vec<String> = calls
        .borrow()
        .iter()
        .filter(|call| {
            call.route == "/0/query"
                && call.param("returnCountOnly").is_none()
                && call.param("objectIds").is_none()
        })
        .map(|call| call.param("resultOffset").unwrap_or("none").to_string())
        .collect();
    assert_eq!(offsets, ["0", "2"]);

    // each page was followed by its native pass, POSTed because the object id
    // list of a full page does not fit in a URL
    let native_ids: Vec<String> = calls
        .borrow()
        .iter()
        .filter(|call| call.route == "/0/query" && call.param("objectIds").is_some())
        .map(|call| {
            assert_eq!(call.method, "POST");
            call.param("objectIds").unwrap_or_default().to_string()
        })
        .collect();
    assert_eq!(native_ids, ["1,2", "3"]);
}

#[test]
fn two_layers_whose_names_clean_to_the_same_text_keep_their_own_features() {
    let mut root = service_root();
    root["layers"][0]["name"] = json!("道路");
    root["tables"][0]["name"] = json!("建物");
    let mut layer = wells_layer();
    layer["name"] = json!("道路");
    let mut table = logs_table();
    table["name"] = json!("建物");
    let (extraction, directory) = run(Fake::new()
        .json("", root)
        .json("/0", layer)
        .json("/1", table)
        .answering("/0/query", wells_pages)
        .answering("/1/query", logs_pages)
        .json("/0/1/attachments", json!({ "attachmentInfos": [] }))
        .json("/0/2/attachments", json!({ "attachmentInfos": [] }))
        .json("/0/3/attachments", json!({ "attachmentInfos": [] })));

    let count = |name: &str| {
        let plan = extraction.sidecar.dataset(name).expect("a plan");
        features(directory.path(), plan.features.as_deref().expect("a file")).len()
    };
    assert_eq!(count("道路"), 3);
    assert_eq!(count("建物"), 2);
}

#[test]
fn every_line_is_an_insert_ptolemy_could_take() {
    let (_extraction, directory) = run(fake());
    let written = features(directory.path(), "features/Wells.ndjson");
    for feature in &written {
        uuid::Uuid::parse_str(&feature.feature_id).expect("the feature id is a uuid");
        // 01 little endian, 01000000 point, and no Z or M in the type code
        assert!(
            feature.geometry_wkb_hex.starts_with("0101000000"),
            "{}",
            feature.geometry_wkb_hex
        );
        // the untransformed original came back from the second pass and rides
        // on the insert as the layer's EPSG code
        let native = feature
            .native_geometry_wkb_hex
            .as_deref()
            .expect("a native original on a transformed layer");
        assert!(native.starts_with("0101000000"), "{native}");
        assert_ne!(native, feature.geometry_wkb_hex);
        assert_eq!(feature.native_srid, Some(3857));
        assert_eq!(feature.native_crs_wkt, None);
    }
    // a table row carries the empty geometry collection instead
    let rows = features(directory.path(), "features/Logs.ndjson");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].geometry_wkb_hex, "010700000000000000");
    assert_eq!(rows[0].properties["note"], "first");
}

#[test]
fn a_date_attribute_is_rewritten_as_rfc3339() {
    let (_extraction, directory) = run(fake());
    let written = features(directory.path(), "features/Wells.ndjson");
    assert_eq!(written[0].properties["drilled"], "2025-04-02T21:51:30Z");
    assert_eq!(written[0].properties["depth"], 12.5);
    assert_eq!(written[0].properties["status"], 1);
    // arcade in ptolemy raises on a property the feature does not have
    assert_eq!(
        written[1].properties.get("drilled"),
        Some(&serde_json::Value::Null)
    );
}

#[test]
fn the_datasets_declare_the_geometry_ptolemy_will_hold() {
    let (extraction, _directory) = run(fake());
    let wells = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    assert_eq!(wells.dataset.srid, 4326);
    assert_eq!(wells.dataset.geometry_type, "point");
    assert_eq!(wells.dataset.created_by, OPERATOR);
    assert_eq!(wells.source_table, "Wells");
    // no GeoPackage on this path, so no layer in one
    assert_eq!(wells.layer, None);
    assert_eq!(extraction.sidecar.geopackage, None);

    let logs = extraction.sidecar.dataset("Logs").expect("the table");
    assert_eq!(logs.dataset.geometry_type, "geometry");
}

#[test]
fn the_schema_declares_the_nearest_type_ptolemy_has() {
    let (extraction, _directory) = run(fake());
    let wells = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    let typed: Vec<(&str, &str, bool)> = wells
        .schema
        .fields
        .iter()
        .map(|field| {
            (
                field.name.as_str(),
                field.field_type.as_str(),
                field.required,
            )
        })
        .collect();
    assert_eq!(
        typed,
        [
            ("objectid", "integer", false),
            ("status", "integer", false),
            ("depth", "float", false),
            ("drilled", "date", false),
        ]
    );
    // the alias is stored on the schema, which is the whole of what happens to it
    assert_eq!(wells.schema.fields[1].alias.as_deref(), Some("Status"));
    assert_eq!(wells.schema.fields[2].alias, None);
}

#[test]
fn the_domains_hold_the_coded_values_and_the_range() {
    let (extraction, _directory) = run(fake());
    let wells = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    assert_eq!(wells.domains.len(), 2);

    let coded = &wells.domains[0];
    assert_eq!(coded.name, "StatusCodes");
    assert_eq!(coded.domain_type, "coded_value");
    // the domain rides on the status field, and that field is an integer
    assert_eq!(coded.field_type, "integer");
    assert_eq!(
        coded.coded_values,
        Some(json!([
            { "code": 1, "name": "Active" },
            { "code": 2, "name": "Plugged" }
        ]))
    );

    let range = &wells.domains[1];
    assert_eq!(range.name, "DepthRange");
    assert_eq!(range.domain_type, "range");
    assert_eq!(range.field_type, "float");
    assert_eq!(range.range_min, Some(0.0));
    assert_eq!(range.range_max, Some(5000.0));
}

#[test]
fn different_domains_of_one_name_stay_apart_and_the_log_names_them() {
    let coded = |field: &str, name: Option<&str>, code: i64| {
        json!({
            "name": field,
            "type": "esriFieldTypeInteger",
            "domain": {
                "type": "codedValue",
                "name": name,
                "codedValues": [{ "name": "Only", "code": code }]
            }
        })
    };
    let mut layer = wells_layer();
    layer["fields"].as_array_mut().expect("the fields").extend([
        coded("casing", Some("StatusCodes"), 10),
        coded("lining", Some("StatusCodes"), 10),
        coded("cap", Some("StatusCodes 2"), 20),
        coded("pump", None, 30),
        coded("motor", None, 40),
    ]);
    layer["subtypes"][0]["domains"]["depth"]["range"] = json!([0, 100]);

    let (extraction, _directory) = run(fake_with_wells(layer));

    let wells = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    let bound = |field: &str| {
        let column = wells
            .schema
            .fields
            .iter()
            .find(|column| column.name == field)
            .expect("the column");
        column.domain.clone().expect("a bound domain")
    };
    assert_eq!(bound("status"), "StatusCodes");
    assert_eq!(bound("casing"), "StatusCodes 3");
    assert_eq!(bound("lining"), "StatusCodes 3");
    assert_eq!(bound("cap"), "StatusCodes 2");
    assert_eq!(bound("pump"), "pump");
    assert_eq!(bound("motor"), "motor");
    assert_eq!(bound("depth"), "DepthRange");
    assert_eq!(
        wells.subtypes[0].domain_assignments["depth"],
        "DepthRange 2"
    );
    let domain = |name: &str| {
        let mut named = wells.domains.iter().filter(|domain| domain.name == name);
        let found = named.next().unwrap_or_else(|| panic!("no domain {name}"));
        assert!(named.next().is_none(), "two domains {name}");
        found
    };
    for (name, code) in [
        ("StatusCodes 3", 10),
        ("StatusCodes 2", 20),
        ("pump", 30),
        ("motor", 40),
    ] {
        assert_eq!(
            domain(name).coded_values,
            Some(json!([{ "code": code, "name": "Only" }]))
        );
    }
    assert_eq!(domain("DepthRange").range_max, Some(5000.0));
    assert_eq!(domain("DepthRange 2").range_max, Some(100.0));

    let losses = |detail: &str| {
        let entry = extraction
            .sidecar
            .log
            .entries
            .iter()
            .find(|entry| entry.detail.starts_with(detail))
            .unwrap_or_else(|| panic!("no entry {detail}"));
        match &entry.action {
            Action::CarriedWithLoss { losses } => losses.join("; "),
            other => panic!("{other:?}"),
        }
    };
    assert!(losses("Domain \"StatusCodes 3\"").contains("another domain called StatusCodes"));
    assert!(losses("Domain \"pump\"").contains("no name"));
}

#[test]
fn the_subtype_names_its_domain_and_leaves_the_id_to_the_loader() {
    let (extraction, _directory) = run(fake());
    let wells = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    assert_eq!(wells.subtypes.len(), 1);
    let active = &wells.subtypes[0];
    assert_eq!(active.code, 1);
    assert_eq!(active.name, "Active");
    assert!(active.is_default);
    assert_eq!(active.subtype_field, "status");
    assert_eq!(active.default_values["depth"], 100);
    assert_eq!(
        active.domain_assignments.get("depth").map(String::as_str),
        Some("DepthRange")
    );
}

#[test]
fn the_relationship_is_keyed_on_the_column_the_table_side_names() {
    let (extraction, _directory) = run(fake());
    assert_eq!(extraction.sidecar.relationships.len(), 1);
    let class = &extraction.sidecar.relationships[0];
    assert_eq!(class.name, "wells_logs");
    assert_eq!(class.origin_dataset, "Wells");
    assert_eq!(class.destination_dataset, "Logs");
    assert_eq!(class.cardinality, "one_to_many");
    assert_eq!(class.origin_primary_key, "objectid");
    // the destination end's keyField, not the origin's
    assert_eq!(class.origin_foreign_key, "well_id");
    assert_eq!(class.mapping, None);
    // the REST layer description carries no labels
    assert!(class.forward_label.is_empty());
    assert!(class.backward_label.is_empty());
    // the service states this one as composite, and the flag goes to ptolemy
    assert!(class.is_composite);
}

#[test]
fn a_mapped_relationship_names_its_mapping_dataset_and_both_of_its_keys() {
    let (mut wells, mut logs) = (wells_layer(), logs_table());
    for (layer, key_in_mapping) in [(&mut wells, "WELL_REF"), (&mut logs, "log_ref")] {
        let end = &mut layer["relationships"][0];
        end["cardinality"] = json!("esriRelCardinalityManyToMany");
        end["relationshipTableId"] = json!(2);
        end["keyFieldInRelationshipTable"] = json!(key_in_mapping);
    }
    let mut root = service_root();
    // two tables called Logs, so the mapping dataset is created under another name
    root["tables"] = json!([{ "id": 1, "name": "Logs" }, { "id": 2, "name": "Logs" }]);
    let mapping_table = json!({
        "id": 2,
        "name": "Logs",
        "objectIdField": "rid",
        "fields": [
            { "name": "rid", "type": "esriFieldTypeOID" },
            { "name": "well_ref", "type": "esriFieldTypeInteger" },
            { "name": "log_ref", "type": "esriFieldTypeInteger" }
        ]
    });
    let fake = Fake::new()
        .json("", root)
        .json("/0", wells)
        .json("/1", logs)
        .json("/2", mapping_table)
        .answering("/0/query", wells_pages)
        .answering("/1/query", logs_pages)
        .json(
            "/2/query",
            json!({
                "count": 1,
                "features": [{ "attributes": { "rid": 1, "well_ref": 1, "log_ref": 2 } }]
            }),
        )
        .json("/0/1/attachments", json!({ "attachmentInfos": [] }))
        .json("/0/2/attachments", json!({ "attachmentInfos": [] }))
        .json("/0/3/attachments", json!({ "attachmentInfos": [] }));
    let (extraction, directory) = run(fake);

    let class = &extraction.sidecar.relationships[0];
    assert_eq!(class.cardinality, "many_to_many");
    assert_eq!(class.origin_primary_key, "objectid");
    assert_eq!(class.origin_foreign_key, "well_ref");
    assert_eq!(
        class.mapping,
        Some(NewRelationshipMapping {
            dataset: "Logs 2".into(),
            destination_primary_key: "well_id".into(),
            destination_foreign_key: "log_ref".into(),
        })
    );
    let mapping = extraction.sidecar.dataset("Logs 2").unwrap();
    let pairs = features(directory.path(), mapping.features.as_deref().unwrap());
    assert_eq!(pairs[0].properties["well_ref"], 1);
    assert_eq!(pairs[0].properties["log_ref"], 2);
}

#[test]
fn an_attachment_is_listed_per_feature_and_written_beside_the_sidecar() {
    let fake = fake();
    let calls = fake.calls();
    let (extraction, directory) = run(fake);

    let routes: Vec<String> = calls
        .borrow()
        .iter()
        .map(|call| call.route.clone())
        .collect();
    assert!(
        routes.contains(&"/0/1/attachments".to_string()),
        "{routes:?}"
    );
    assert!(
        !routes.contains(&"/0/queryAttachments".to_string()),
        "the layer does not support queryAttachments: {routes:?}"
    );

    assert_eq!(extraction.sidecar.attachments.len(), 1);
    let attachment = added(&extraction.sidecar.attachments[0]);
    assert_eq!(attachment.dataset, "Wells");
    assert_eq!(attachment.name, "pic.png");
    assert_eq!(attachment.content_type.as_deref(), Some("image/png"));
    assert_eq!(attachment.created_by, OPERATOR);
    assert_eq!(attachment.metadata["attachment_id"], 1);
    assert_eq!(attachment.metadata["object_id"], "1");
    assert_eq!(attachment.metadata["source_layer"], "Wells");

    // the file the loader will read, and the feature it hangs off
    let blob = directory.path().join(&attachment.file);
    assert!(
        attachment.file.starts_with("attachments/"),
        "{}",
        attachment.file
    );
    assert_eq!(std::fs::read(&blob).expect("the blob"), BLOB);
    let written = features(directory.path(), "features/Wells.ndjson");
    assert!(
        written
            .iter()
            .any(|feature| feature.feature_id == attachment.feature_id),
        "the attachment names a feature the extraction did not write"
    );
}

fn run_with_blob(answered: &'static [u8], size: Option<usize>) -> Extraction {
    let mut info = json!({ "id": 1, "name": "pic.json", "contentType": "application/json" });
    if let Some(size) = size {
        info["size"] = json!(size);
    }
    let (extraction, _directory) = run(Fake::new()
        .json("", service_root())
        .json("/0", wells_layer())
        .json("/1", logs_table())
        .answering("/0/query", wells_pages)
        .answering("/1/query", logs_pages)
        .json("/0/1/attachments", json!({ "attachmentInfos": [info] }))
        .json("/0/2/attachments", json!({ "attachmentInfos": [] }))
        .json("/0/3/attachments", json!({ "attachmentInfos": [] }))
        .answering("/0/1/attachments/1", move |_| answered.to_vec()));
    extraction
}

#[test]
fn an_answer_that_is_not_the_attachment_is_left_out_with_the_reason() {
    const EXPIRED: &[u8] = br#"{"error":{"code":498,"message":"Invalid token."}}"#;
    const CUT_SHORT: &[u8] = b"half of a phot";
    for (answered, size, reason) in [
        (EXPIRED, Some(204_800), "(498): Invalid token."),
        (EXPIRED, None, "(498): Invalid token."),
        (CUT_SHORT, Some(204_800), "14 bytes"),
    ] {
        let extraction = run_with_blob(answered, size);
        assert!(extraction.sidecar.attachments.is_empty());
        let entries = format!("{:?}", extraction.sidecar.log.entries);
        assert!(entries.contains(reason), "no {reason} in {entries}");
    }
}

#[test]
fn an_attachment_that_is_json_itself_is_carried() {
    const LOG: &[u8] = br#"{"error":"pump 4 stopped"}"#;
    let extraction = run_with_blob(LOG, Some(LOG.len()));
    assert_eq!(extraction.sidecar.attachments.len(), 1);
}

#[test]
fn a_layer_that_supports_it_is_listed_in_one_query_attachments_call() {
    let fake = fake_with_query_attachments();
    let calls = fake.calls();
    let (extraction, directory) = run(fake);

    let listed: Vec<String> = calls
        .borrow()
        .iter()
        .filter(|call| call.route == "/0/queryAttachments")
        .map(|call| call.param("objectIds").unwrap_or("none").to_string())
        .collect();
    assert_eq!(listed, ["1,2,3"]);

    // the stray group named object id 99, which no feature was written for, so
    // there is nothing to attach it to and it is not in the sidecar
    assert_eq!(extraction.sidecar.attachments.len(), 1);
    let attachment = added(&extraction.sidecar.attachments[0]);
    assert_eq!(attachment.name, "pic.png");
    assert_eq!(
        std::fs::read(directory.path().join(&attachment.file)).expect("the blob"),
        BLOB
    );

    let orphan = extraction.sidecar.log.entries.iter().any(|entry| {
        entry.kind == ItemKind::EmbeddedResource
            && matches!(&entry.action, Action::CarriedWithLoss { losses } if losses
                .iter()
                .any(|loss| loss.contains("object id 99")))
    });
    assert!(
        orphan,
        "the log says nothing about object id 99: {:#?}",
        extraction.sidecar.log.entries
    );
}

#[test]
fn the_log_names_the_reprojection_and_where_the_drawing_went() {
    let (extraction, _directory) = run(fake());
    let entries = &extraction.sidecar.log.entries;
    assert_eq!(extraction.sidecar.log.operator, OPERATOR);

    let reprojected = entries.iter().any(|entry| match &entry.action {
        Action::CarriedWithLoss { losses } => losses
            .iter()
            .any(|loss| loss.contains("EPSG:3857") && loss.contains("second pass")),
        _ => false,
    });
    assert!(reprojected, "no entry names the transform: {entries:#?}");

    let renderer = entries
        .iter()
        .find(|entry| entry.kind == ItemKind::Styling)
        .unwrap_or_else(|| panic!("no styling entry: {entries:#?}"));
    assert_eq!(renderer.detail, "simple renderer");
    assert_eq!(renderer.destination.as_deref(), Some("symbology of Wells"));
    // carried whole and still approximated: ptolemy holds the document and
    // nothing in the platform reads the format yet
    let Action::CarriedWithLoss { losses } = &renderer.action else {
        panic!("the drawing info was not carried: {renderer:#?}");
    };
    assert!(
        losses[0].contains("carried verbatim") && losses[0].contains("reads that format yet"),
        "{losses:#?}"
    );
}

/// The whole `drawingInfo` lands on the dataset plan, byte for byte, because
/// nothing here reads it and a model of it would be a claim about which parts of
/// an Esri symbol matter.
#[test]
fn the_drawing_info_is_carried_verbatim_onto_the_dataset() {
    let (extraction, _directory) = run(fake());
    let wells = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    assert_eq!(wells.drawing_info.as_ref(), Some(&wells_drawing_info()));
    // the parts no field of verne's holds are in there too
    let carried = wells.drawing_info.as_ref().expect("the drawing info");
    assert_eq!(carried["renderer"]["symbol"]["style"], "esriSMSCircle");
    assert_eq!(carried["labelingInfo"][0]["labelExpression"], "[objectid]");
    assert_eq!(carried["transparency"], 25);

    // a table that publishes none carries none, and absent is how the sidecar
    // says the source said nothing about drawing
    let logs = extraction.sidecar.dataset("Logs").expect("the table");
    assert_eq!(logs.drawing_info, None);
    let json = serde_json::to_value(&extraction.sidecar).expect("serialises");
    let plan = json["datasets"]
        .as_array()
        .expect("the datasets")
        .iter()
        .find(|plan| plan["dataset"]["name"] == "Logs")
        .expect("the table's plan");
    assert!(
        plan.as_object()
            .expect("an object")
            .get("drawing_info")
            .is_none(),
        "{plan}"
    );
}
