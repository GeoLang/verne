//! What a delta extraction writes: the operations since a previous full
//! extraction of the same service, paired by object id. The fixture's second
//! state changes one feature, leaves one alone, adds one and drops one, so
//! the delta is exactly one update, one insert and one delete.
//!
//! The attachments are diffed the same way, and here they carry no global id at
//! all: this service keeps none, so what pairs them is the feature they hang off
//! and the name they are under. `changes.rs` is where the same diff pairs on the
//! global id a service that has them states.

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use common::{Fake, ROOT, logs_table, service_root, wells_layer};
use serde_json::json;
use verne_arcgis::{ArcgisError, ArcgisSource, Extraction};
use verne_core::{Action, AttachmentOp, FeatureOp, ItemKind, NewFeature};

const OPERATOR: &str = "verne-arcgis test";

/// A Date attribute as the service sends it, epoch milliseconds.
const DRILLED: i64 = 1743630690000;

/// The blobs the fixture holds. The photo on well 1 grows between the two
/// states, which is the whole of what a listing says about a changed
/// attachment; the plan on well 2 does not move, the notes beside it are gone in
/// the second state, the picture on well 3 goes when that feature does, and the
/// log on well 4 arrives with it.
const PHOTO_BYTES: &[u8] = b"\x89PNG the first";
const PHOTO_AGAIN: &[u8] = b"\x89PNG the second, longer";
const PLAN_BYTES: &[u8] = b"%PDF plan";
const NOTES_BYTES: &[u8] = b"notes on the well";
const SITE_BYTES: &[u8] = b"\xff\xd8site";
const LOGS_BYTES: &[u8] = b"%PDF logs";

fn param<'a>(params: &'a [(&str, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(held, _)| *held == name)
        .map(|(_, value)| value.as_str())
}

/// The native second pass, shared by both states: the page's rows again by
/// object id, untransformed.
fn native_page(oids: &str) -> Vec<u8> {
    let natives: Vec<serde_json::Value> = oids
        .split(',')
        .map(|oid| {
            let oid: i64 = oid.parse().expect("an object id");
            json!({
                "attributes": { "objectid": oid },
                "geometry": { "x": 389600.0 + oid as f64, "y": 6540000.0 }
            })
        })
        .collect();
    serde_json::to_vec(&json!({ "objectIdFieldName": "objectid", "features": natives }))
        .expect("the native page serialises")
}

/// The first state of the point layer: features 1, 2 and 3.
fn wells_full(params: &[(&str, String)]) -> Vec<u8> {
    if param(params, "returnCountOnly").is_some() {
        return serde_json::to_vec(&json!({ "count": 3 })).expect("the count serialises");
    }
    if let Some(oids) = param(params, "objectIds") {
        return native_page(oids);
    }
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

/// The second state: 1 got deeper, 2 is as it was, 3 vanished, 4 is new.
fn wells_changed(params: &[(&str, String)]) -> Vec<u8> {
    if param(params, "returnCountOnly").is_some() {
        return serde_json::to_vec(&json!({ "count": 3 })).expect("the count serialises");
    }
    if let Some(oids) = param(params, "objectIds") {
        return native_page(oids);
    }
    let page = match param(params, "resultOffset") {
        Some("0") => json!({
            "objectIdFieldName": "objectid",
            "features": [
                {
                    "attributes": { "objectid": 1, "status": 1, "depth": 13.0, "drilled": DRILLED },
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
                "attributes": { "objectid": 4, "status": 1, "depth": 55.0, "drilled": null },
                "geometry": { "x": 3.8, "y": 50.4 }
            }]
        }),
        other => panic!("the extraction asked for offset {other:?}"),
    };
    serde_json::to_vec(&page).expect("the page serialises")
}

/// The table holds the same two rows in both states.
fn logs_pages(params: &[(&str, String)]) -> Vec<u8> {
    if param(params, "returnCountOnly").is_some() {
        return serde_json::to_vec(&json!({ "count": 2 })).expect("the count serialises");
    }
    let page = json!({
        "objectIdFieldName": "objectid",
        "features": [
            { "attributes": { "objectid": 1, "well_id": 1, "note": "first" } },
            { "attributes": { "objectid": 2, "well_id": 1, "note": "second" } }
        ]
    });
    serde_json::to_vec(&page).expect("the page serialises")
}

/// One attachment as the listing route states it. No `globalId`: the layer
/// declares no global id column, which is how a service that keeps none answers.
fn info(id: i64, name: &str, kind: &str, bytes: &[u8]) -> serde_json::Value {
    json!({ "id": id, "name": name, "contentType": kind, "size": bytes.len() })
}

/// The listing routes, one per object id, because the layer does not support
/// `queryAttachments`. An object id with no route here is a panic, which is what
/// says which features a pass asked about.
fn listings(fake: Fake, held: &[(i64, Vec<serde_json::Value>)]) -> Fake {
    held.iter().fold(fake, |fake, (oid, infos)| {
        fake.json(
            &format!("/0/{oid}/attachments"),
            json!({ "attachmentInfos": infos }),
        )
    })
}

/// The first state: a photo on well 1, a plan and some notes on well 2, and a
/// picture of the site on well 3.
fn full_fake() -> Fake {
    listings(
        Fake::new()
            .json("", service_root())
            .json("/0", wells_layer())
            .json("/1", logs_table())
            .answering("/0/query", wells_full)
            .answering("/1/query", logs_pages),
        &[
            (1, vec![info(1, "photo.png", "image/png", PHOTO_BYTES)]),
            (
                2,
                vec![
                    info(2, "plan.pdf", "application/pdf", PLAN_BYTES),
                    info(3, "notes.txt", "text/plain", NOTES_BYTES),
                ],
            ),
            (3, vec![info(4, "site.jpg", "image/jpeg", SITE_BYTES)]),
        ],
    )
    .answering("/0/1/attachments/1", |_| PHOTO_BYTES.to_vec())
    .answering("/0/2/attachments/2", |_| PLAN_BYTES.to_vec())
    .answering("/0/2/attachments/3", |_| NOTES_BYTES.to_vec())
    .answering("/0/3/attachments/4", |_| SITE_BYTES.to_vec())
}

/// The second state: the photo is bigger, the plan is as it was, the notes are
/// gone, well 3 took its picture with it, and well 4 arrived with a log.
///
/// The plan's blob route is missing on purpose. An unchanged attachment is not
/// fetched again, and asking for it would panic the fake.
fn changed_fake() -> Fake {
    listings(
        Fake::new()
            .json("", service_root())
            .json("/0", wells_layer())
            .json("/1", logs_table())
            .answering("/0/query", wells_changed)
            .answering("/1/query", logs_pages),
        &[
            (1, vec![info(1, "photo.png", "image/png", PHOTO_AGAIN)]),
            (2, vec![info(2, "plan.pdf", "application/pdf", PLAN_BYTES)]),
            (4, vec![info(5, "logs.pdf", "application/pdf", LOGS_BYTES)]),
        ],
    )
    .answering("/0/1/attachments/1", |_| PHOTO_AGAIN.to_vec())
    .answering("/0/4/attachments/5", |_| LOGS_BYTES.to_vec())
}

fn extract_full(directory: &Path) -> Extraction {
    ArcgisSource::open_with(Box::new(full_fake()), ROOT)
        .expect("the fixture opens")
        .extract(directory, OPERATOR)
        .expect("the full extraction runs")
}

fn extract_delta(directory: &Path, previous: &Path) -> Extraction {
    ArcgisSource::open_with(Box::new(changed_fake()), ROOT)
        .expect("the fixture opens")
        .extract_since(directory, OPERATOR, previous)
        .expect("the delta extraction runs")
}

fn ops(directory: &Path, relative: &str) -> Vec<FeatureOp> {
    let text = std::fs::read_to_string(directory.join(relative))
        .unwrap_or_else(|error| panic!("reading {relative}: {error}"));
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{line}: {error}")))
        .collect()
}

/// The feature id the full extraction minted for each object id.
fn minted(directory: &Path) -> BTreeMap<i64, String> {
    let text = std::fs::read_to_string(directory.join("features/Wells.ndjson")).expect("the file");
    text.lines()
        .map(|line| {
            let feature: NewFeature = serde_json::from_str(line).expect("an insert line");
            (
                feature.properties["objectid"].as_i64().expect("an oid"),
                feature.feature_id,
            )
        })
        .collect()
}

#[test]
fn the_delta_is_one_update_one_insert_and_one_delete() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let ids = minted(full.path());
    let extraction = extract_delta(delta.path(), full.path());

    let written = ops(delta.path(), "features/Wells.ndjson");
    assert_eq!(written.len(), 3, "{written:#?}");

    let updates: Vec<_> = written
        .iter()
        .filter_map(|op| match op {
            FeatureOp::Update(update) => Some(update),
            _ => None,
        })
        .collect();
    assert_eq!(updates.len(), 1, "{written:#?}");
    // the update keeps the id the full extraction minted, which is what
    // makes it an edit of that feature rather than a second copy
    assert_eq!(updates[0].feature_id, ids[&1]);
    let properties = updates[0]
        .properties
        .as_ref()
        .expect("properties ride on an update");
    assert_eq!(properties["depth"], 13.0);
    assert!(updates[0].geometry_wkb_hex.is_some());
    // the original rides on the update too: ptolemy reads an omitted one as
    // "no original", never as inherited
    assert!(updates[0].native_geometry_wkb_hex.is_some());
    assert_eq!(updates[0].native_srid, Some(3857));

    let inserts: Vec<_> = written
        .iter()
        .filter_map(|op| match op {
            FeatureOp::Insert(insert) => Some(insert),
            _ => None,
        })
        .collect();
    assert_eq!(inserts.len(), 1, "{written:#?}");
    assert_eq!(inserts[0].properties["objectid"], 4);
    assert!(
        !ids.values().any(|id| *id == inserts[0].feature_id),
        "a new feature must get a fresh id"
    );

    let deletes: Vec<_> = written
        .iter()
        .filter_map(|op| match op {
            FeatureOp::Delete(delete) => Some(delete),
            _ => None,
        })
        .collect();
    assert_eq!(deletes.len(), 1, "{written:#?}");
    assert_eq!(deletes[0].feature_id, ids[&3]);

    assert!(extraction.sidecar.incremental);
    let plan = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    assert_eq!(plan.object_id_field.as_deref(), Some("objectid"));
    let counted = extraction.sidecar.log.entries.iter().any(|entry| {
        entry.location == "Wells" && entry.detail == "1 inserted, 1 updated, 1 deleted; 1 unchanged"
    });
    assert!(counted, "{:#?}", extraction.sidecar.log.entries);
}

/// The service stopped paging and answers two of its three rows.
fn wells_cut_short(params: &[(&str, String)]) -> Vec<u8> {
    if param(params, "returnCountOnly").is_some() || param(params, "objectIds").is_some() {
        return wells_full(params);
    }
    wells_full(&[("resultOffset", "0".to_string())])
}

#[test]
fn a_layer_that_was_not_read_whole_gets_no_deletes() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let mut layer = wells_layer();
    layer["advancedQueryCapabilities"]["supportsPagination"] = json!(false);
    let cut_short = listings(
        Fake::new()
            .json("", service_root())
            .json("/0", layer)
            .json("/1", logs_table())
            .answering("/0/query", wells_cut_short)
            .answering("/1/query", logs_pages),
        &[
            (1, vec![info(1, "photo.png", "image/png", PHOTO_BYTES)]),
            (
                2,
                vec![
                    info(2, "plan.pdf", "application/pdf", PLAN_BYTES),
                    info(3, "notes.txt", "text/plain", NOTES_BYTES),
                ],
            ),
            (3, vec![info(4, "site.jpg", "image/jpeg", SITE_BYTES)]),
        ],
    );

    let extraction = ArcgisSource::open_with(Box::new(cut_short), ROOT)
        .expect("the fixture opens")
        .extract_since(delta.path(), OPERATOR, full.path())
        .expect("the delta extraction runs");

    let written = ops(delta.path(), "features/Wells.ndjson");
    assert!(written.is_empty(), "{written:#?}");
    let entries = &extraction.sidecar.log.entries;
    assert!(
        entries.iter().any(|entry| matches!(
            &entry.action,
            Action::CarriedWithLoss { losses } if losses.iter().any(|loss| loss.starts_with(
                "1 feature of the previous extraction is not in the part of the layer that was read"
            ))
        )),
        "{entries:#?}"
    );
}

#[test]
fn an_unchanged_table_is_an_empty_delta_with_its_rows_counted() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let extraction = extract_delta(delta.path(), full.path());

    assert!(ops(delta.path(), "features/Logs.ndjson").is_empty());
    let counted = extraction.sidecar.log.entries.iter().any(|entry| {
        entry.location == "Logs" && entry.detail == "0 inserted, 0 updated, 0 deleted; 2 unchanged"
    });
    assert!(counted, "{:#?}", extraction.sidecar.log.entries);
}

#[test]
fn a_child_row_that_moved_to_another_parent_is_updated_with_its_new_key() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let moved = changed_fake().replacing("/1/query", |params| {
        let mut page: serde_json::Value = serde_json::from_slice(&logs_pages(params)).unwrap();
        if let Some(row) = page.pointer_mut("/features/1/attributes") {
            row["well_id"] = json!(2);
        }
        serde_json::to_vec(&page).unwrap()
    });
    ArcgisSource::open_with(Box::new(moved), ROOT)
        .expect("the fixture opens")
        .extract_since(delta.path(), OPERATOR, full.path())
        .expect("the delta extraction runs");

    let written = ops(delta.path(), "features/Logs.ndjson");
    let [FeatureOp::Update(update)] = written.as_slice() else {
        panic!("one update: {written:#?}");
    };
    let properties = update.properties.as_ref().unwrap();
    assert_eq!(properties["objectid"], 2);
    assert_eq!(properties["well_id"], 2);
}

/// The relationship classes and the style were created when the full extraction
/// was loaded, and a delta does not repeat either. The log says where both
/// stand.
#[test]
fn a_delta_repeats_no_relationships_or_style() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let extraction = extract_delta(delta.path(), full.path());

    assert!(extraction.sidecar.relationships.is_empty());
    // no drawing info either, so a delta load has nothing to re-post and the
    // sidecar holds no document no load reads
    assert!(
        extraction
            .sidecar
            .datasets
            .iter()
            .all(|plan| plan.drawing_info.is_none()),
        "{:#?}",
        extraction.sidecar.datasets
    );
    let entries = &extraction.sidecar.log.entries;
    let styling = entries
        .iter()
        .find(|entry| entry.kind == ItemKind::Styling)
        .unwrap_or_else(|| panic!("no styling entry: {entries:#?}"));
    assert!(
        matches!(&styling.action, Action::Skipped { reason } if reason.contains("not sent again")),
        "{styling:#?}"
    );
    let relationship = entries
        .iter()
        .find(|entry| entry.kind == ItemKind::Relationship)
        .unwrap_or_else(|| panic!("no relationship entry: {entries:#?}"));
    assert!(
        matches!(&relationship.action, Action::Skipped { reason } if reason.contains("does not repeat them")),
        "{relationship:#?}"
    );
}

// ─── Attachments ────────────────────────────────────────────────────

/// The feature id each object id was inserted under by a delta, off its
/// operation file.
fn inserted(directory: &Path) -> BTreeMap<i64, String> {
    ops(directory, "features/Wells.ndjson")
        .into_iter()
        .filter_map(|op| match op {
            FeatureOp::Insert(insert) => Some((
                insert.properties["objectid"].as_i64().expect("an oid"),
                insert.feature_id,
            )),
            _ => None,
        })
        .collect()
}

/// Every attachment operation a delta wrote, as `(kind, feature id, name)`, in
/// the order the sidecar holds them, which is the order the loader applies them.
fn attachment_ops(extraction: &Extraction) -> Vec<(&'static str, String, String)> {
    extraction
        .sidecar
        .attachments
        .iter()
        .map(|op| {
            let kind = match op {
                AttachmentOp::Add(_) => "add",
                AttachmentOp::Update(_) => "update",
                AttachmentOp::Delete(_) => "delete",
            };
            (kind, op.feature_id().to_string(), op.name().to_string())
        })
        .collect()
}

/// The point layer's attachment rows: the one the inventory judged, then the
/// counts of what the diff came to, which is written only where something moved.
fn attachment_entries(extraction: &Extraction) -> Vec<&verne_core::LogEntry> {
    extraction
        .sidecar
        .log
        .entries
        .iter()
        .filter(|entry| entry.kind == ItemKind::EmbeddedResource && entry.location == "Wells")
        .collect()
}

fn attachment_counts(extraction: &Extraction) -> &verne_core::LogEntry {
    let entries = attachment_entries(extraction);
    entries
        .get(1)
        .copied()
        .unwrap_or_else(|| panic!("no counts row: {entries:#?}"))
}

/// The bytes a delta wrote for the one operation of `kind` on `name`.
fn blob(extraction: &Extraction, directory: &Path, name: &str) -> Vec<u8> {
    let file = extraction
        .sidecar
        .attachments
        .iter()
        .find_map(|op| match op {
            AttachmentOp::Add(held) | AttachmentOp::Update(held) if held.name == name => {
                Some(held.file.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "nothing carries {name}: {:#?}",
                extraction.sidecar.attachments
            )
        });
    std::fs::read(directory.join(&file)).unwrap_or_else(|error| panic!("reading {file}: {error}"))
}

/// The local diff lists the attachments again and pairs them with the ones the
/// full extraction carried. This service keeps no attachment global ids, so what
/// pairs them is the object id and the name: the photo grew, so its bytes are
/// fetched and go up as a replacement of the copy already loaded rather than as a
/// second one; the log on the row this delta inserted is an add; the notes are
/// gone and so is well 3, and both of their attachments are deletes.
///
/// The delete of well 3's picture is the one ptolemy cannot be left to do:
/// deleting a feature there writes a new version of it and leaves the
/// attachments hanging off it in place, so nothing but this operation takes the
/// blob out.
#[test]
fn the_local_diff_carries_the_attachments_that_moved() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let wells = minted(full.path());
    let extraction = extract_delta(delta.path(), full.path());

    assert_eq!(
        attachment_ops(&extraction),
        vec![
            ("update", wells[&1].clone(), "photo.png".to_string()),
            (
                "add",
                inserted(delta.path())[&4].clone(),
                "logs.pdf".to_string()
            ),
            ("delete", wells[&2].clone(), "notes.txt".to_string()),
            ("delete", wells[&3].clone(), "site.jpg".to_string()),
        ]
    );
    assert_eq!(blob(&extraction, delta.path(), "photo.png"), PHOTO_AGAIN);
    assert_eq!(blob(&extraction, delta.path(), "logs.pdf"), LOGS_BYTES);

    let counts = attachment_counts(&extraction);
    assert_eq!(
        counts.detail,
        "1 attachment added, 1 replaced, 2 deleted; 1 unchanged"
    );
    assert_eq!(counts.action, Action::Carried);
    assert_eq!(
        counts.destination.as_deref(),
        Some("attachments of Wells"),
        "{counts:#?}"
    );
}

/// An attachment that did not move costs no bytes: the listing says the size it
/// is, the sidecar says the size it was loaded at, and that is the whole of the
/// comparison. The fake holds no route for its blob, so asking would have
/// panicked as well.
#[test]
fn an_unchanged_attachment_is_not_fetched_again() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let fake = changed_fake();
    let calls = fake.calls();
    ArcgisSource::open_with(Box::new(fake), ROOT)
        .expect("the fixture opens")
        .extract_since(delta.path(), OPERATOR, full.path())
        .expect("the delta extraction runs");

    let asked: Vec<String> = calls
        .borrow()
        .iter()
        .map(|call| call.route.clone())
        .collect();
    assert!(
        !asked.contains(&"/0/2/attachments/2".to_string()),
        "the unchanged blob was fetched again: {asked:#?}"
    );
    // it was listed, which is how the diff knew, and the deleted feature's
    // attachments were not listed at all: it holds no feature to hang one off
    assert!(
        asked.contains(&"/0/2/attachments".to_string()),
        "{asked:#?}"
    );
    assert!(
        !asked.contains(&"/0/3/attachments".to_string()),
        "{asked:#?}"
    );
}

/// Two attachments of one name on one feature cannot be told apart on the name,
/// and neither can the loader when it goes looking for the copy to replace, so
/// the group is counted and named. The rest of the diff still lands.
#[test]
fn an_ambiguous_name_is_counted_rather_than_paired() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let wells = minted(full.path());
    let twin = listings(
        Fake::new()
            .json("", service_root())
            .json("/0", wells_layer())
            .json("/1", logs_table())
            .answering("/0/query", wells_changed)
            .answering("/1/query", logs_pages),
        &[
            (1, vec![info(1, "photo.png", "image/png", PHOTO_BYTES)]),
            (
                2,
                vec![
                    info(2, "plan.pdf", "application/pdf", PLAN_BYTES),
                    info(6, "plan.pdf", "application/pdf", PLAN_BYTES),
                    info(3, "notes.txt", "text/plain", NOTES_BYTES),
                ],
            ),
            (4, vec![]),
        ],
    );
    let extraction = ArcgisSource::open_with(Box::new(twin), ROOT)
        .expect("the fixture opens")
        .extract_since(delta.path(), OPERATOR, full.path())
        .expect("an ambiguous name is not a failed extraction");

    // nothing was written for either copy of the plan, and what did move still
    // came across
    assert_eq!(
        attachment_ops(&extraction),
        vec![("delete", wells[&3].clone(), "site.jpg".to_string())]
    );
    let counts = attachment_counts(&extraction);
    assert_eq!(
        counts.detail,
        "0 attachments added, 0 replaced, 1 deleted; 2 unchanged"
    );
    let Action::CarriedWithLoss { losses } = &counts.action else {
        panic!("{counts:#?}");
    };
    assert!(
        losses.iter().any(|loss| loss.contains("plan.pdf")
            && loss.contains("2 attachments")
            && loss.contains("none of them were paired")),
        "{losses:#?}"
    );
}

/// A delta's feature files hold only what changed, so diffing against one
/// would read every unchanged feature as vanished.
#[test]
fn a_delta_of_a_delta_is_refused() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    let again = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    extract_delta(delta.path(), full.path());

    let refused = ArcgisSource::open_with(Box::new(changed_fake()), ROOT)
        .expect("the fixture opens")
        .extract_since(again.path(), OPERATOR, delta.path())
        .expect_err("a delta is not a basis");
    assert!(
        matches!(refused, ArcgisError::DeltaPrevious { .. }),
        "{refused}"
    );
}

/// An extraction written before deltas existed recorded no object id field,
/// so there is nothing to pair on and the honest answer is no delta at all,
/// not a duplicate of every feature.
#[test]
fn a_previous_without_an_object_id_field_yields_no_delta() {
    let full = tempfile::tempdir().expect("tempdir");
    let delta = tempfile::tempdir().expect("tempdir");
    extract_full(full.path());
    let sidecar_path = full.path().join("sidecar.json");
    let mut sidecar: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sidecar_path).expect("the sidecar"))
            .expect("json");
    for dataset in sidecar["datasets"].as_array_mut().expect("datasets") {
        dataset
            .as_object_mut()
            .expect("an object")
            .remove("object_id_field");
    }
    std::fs::write(&sidecar_path, sidecar.to_string()).expect("rewritten");

    let extraction = extract_delta(delta.path(), full.path());
    let plan = extraction
        .sidecar
        .dataset("Wells")
        .expect("the point layer");
    assert_eq!(plan.features, None);
    assert!(!delta.path().join("features/Wells.ndjson").exists());
    let said = extraction.sidecar.log.entries.iter().any(|entry| {
        matches!(&entry.action, Action::Skipped { reason } if reason.contains("recorded no object id field"))
    });
    assert!(said, "{:#?}", extraction.sidecar.log.entries);
}
