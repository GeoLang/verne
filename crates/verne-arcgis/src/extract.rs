//! Extracting a feature service into a form ptolemy accepts.
//!
//! The same contract as the gdb extraction, minus the GeoPackage, so the
//! feature files and the sidecar are the whole of what lands on disk. Nothing here decides whether
//! a thing can be carried: that was decided in `verdict.rs`, and the log
//! restates the verdict rather than forming a second opinion.
//!
//! The features come down `/query` a page at a time, asked for in EPSG:4326,
//! so the service transforms and verne only encodes. A page is asked for
//! again until the service stops saying `exceededTransferLimit`, which its
//! docs say can outlive the last full page.
//!
//! A delta reads the same route: what a change file changes is which rows are
//! asked for, not how they are read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use verne_core::{
    ATTACHMENTS_DIR, AttachmentOp, DatasetPlan, DeleteAttachment, DeleteFeature, ExtractionLog,
    FEATURES_DIR, FeatureOp, Item, ItemKind, MAX_FEATURE_BYTES, NewAttachment, NewAttributeRule,
    NewDataset, NewDomain, NewFeature, NewField, NewRelationship, NewSchema, NewSubtype, RowCheck,
    SIDECAR_FILE, Sidecar, Source, UpdateFeature, check_rows, dataset_file_name, fnv1a,
    safe_file_name,
};

use crate::changes::{
    self, AttachmentEdits, AttachmentRecord, ChangeFile, LayerChanges, LayerGen, RecordedGen,
    RecordedGens,
};
use crate::client::{Fetch, attachment_file, json, json_post};
use crate::geometry::{EMPTY_GEOMETRY, EsriGeometry, Position};
use crate::service::{Layer, text};
use crate::verdict::{self, Pairing};
use crate::{ArcgisError, ArcgisSource};

/// The srid every dataset declares: what its geometry is by the time ptolemy
/// has it, because every query asked the service for it.
const PTOLEMY_SRID: i32 = 4326;

/// The page size when a layer names no `maxRecordCount` of its own.
const DEFAULT_PAGE: u64 = 1000;

/// How many object ids go in one `queryAttachments` request. Bounded by URL
/// length rather than by any documented limit.
const ATTACHMENT_BATCH: usize = 100;

/// Where an extraction landed. No GeoPackage on this path: the sidecar's
/// `geopackage` is absent and the loader already reads that as none.
#[derive(Debug, Clone)]
pub struct Extraction {
    pub directory: PathBuf,
    pub sidecar_path: PathBuf,
    pub sidecar: Sidecar,
}

impl ArcgisSource {
    /// Read the service and write it out into `directory`.
    ///
    /// `&self` throughout: every request is a read, and everything written
    /// goes into the extraction directory. The `operator` is recorded in the
    /// log, which is what makes an extraction accountable rather than
    /// anonymous.
    pub fn extract(&self, directory: &Path, operator: &str) -> Result<Extraction, ArcgisError> {
        self.extract_inner(directory, operator, None)
    }

    /// Read the service again and write only what changed since `previous`,
    /// an earlier extraction of it, as insert, update and delete operations
    /// `verne load` commits onto the datasets the first load created.
    ///
    /// What changed is asked of the service where it can be: a previous
    /// extraction that recorded the generations it read at, against a service
    /// still tracking changes, means `extractChanges` names the object ids
    /// edited since and only those rows are fetched. Otherwise the diff is
    /// verne's own, and the whole current state is fetched and paired with the
    /// previous feature files by object id, with a hash of geometry and
    /// properties deciding changed from unchanged. The report says which of
    /// the two ran and why.
    ///
    /// A delta of a delta rides the `extractChanges` path and only that one.
    /// Both halves of the basis chain there: the generation is the server's own
    /// cursor, and the object id index each delta writes down says which
    /// feature id ptolemy holds every row under, which its feature files cannot
    /// because they hold only the rows it touched. A delta with no index, or a
    /// run that would fall back to the local diff, is refused: the local diff
    /// would read every row the previous delta left alone as vanished.
    pub fn extract_since(
        &self,
        directory: &Path,
        operator: &str,
        previous: &Path,
    ) -> Result<Extraction, ArcgisError> {
        let sidecar_path = previous.join(SIDECAR_FILE);
        let text = std::fs::read_to_string(&sidecar_path).map_err(|source| ArcgisError::Read {
            path: sidecar_path.display().to_string(),
            source,
        })?;
        let sidecar = Sidecar::from_json(&text).map_err(|error| ArcgisError::BadPrevious {
            path: sidecar_path.display().to_string(),
            message: error.to_string(),
        })?;
        // asked before the service is, so a run that cannot be paired does not
        // start a job on the server either
        if sidecar.incremental
            && let Some(reason) = unindexed(previous, &sidecar)
        {
            return Err(ArcgisError::DeltaPrevious {
                path: previous.display().to_string(),
                reason,
            });
        }
        let path = self.delta_path(changes::read(previous)?.as_ref())?;
        if let (true, DeltaPath::LocalDiff(reason)) = (sidecar.incremental, &path) {
            return Err(ArcgisError::DeltaPrevious {
                path: previous.display().to_string(),
                reason: format!(
                    "{reason}, and a local diff would read every row that delta left alone as vanished"
                ),
            });
        }
        self.extract_inner(
            directory,
            operator,
            Some(Previous {
                directory: previous.to_path_buf(),
                sidecar,
                path,
            }),
        )
    }

    /// Whether this delta can ride `extractChanges`, and the change file when
    /// it can.
    ///
    /// All or nothing: one run has one meaning, so a single layer without a
    /// recorded generation or without an object id field puts the whole
    /// service on the local diff rather than leaving a report whose counts
    /// were arrived at two different ways.
    fn delta_path(&self, recorded: Option<&RecordedGens>) -> Result<DeltaPath, ArcgisError> {
        let service = &self.service;
        let local = |reason: String| Ok(DeltaPath::LocalDiff(reason));
        let Some(recorded) = recorded else {
            return local(
                "the previous extraction recorded no server generations, so there is no cursor to send back and the whole service was read again and diffed locally".into(),
            );
        };
        if !service.change_tracking {
            return local(
                "the service no longer states ChangeTracking among its capabilities, so extractChanges has no window to answer for and the whole service was read again and diffed locally".into(),
            );
        }
        let mut gens: Vec<LayerGen> = Vec::new();
        for layer in service.layers.iter().filter(|layer| layer.queryable()) {
            let Some(server_gen) = recorded.of_layer(layer.id) else {
                return local(format!(
                    "the previous extraction recorded no generation for layer {} ({}), and a change file covers the layers it was asked about or none, so the whole service was read again and diffed locally",
                    layer.id, layer.name
                ));
            };
            if layer.object_id_field.is_none() {
                return local(format!(
                    "{} names no object id field, so the object ids a change file holds could not be paired with anything, and the whole service was read again and diffed locally",
                    layer.name
                ));
            }
            gens.push(LayerGen {
                id: layer.id,
                server_gen,
            });
        }
        if gens.is_empty() {
            return local(
                "the service lists no layer that answers a query, so there is nothing to ask extractChanges about".into(),
            );
        }
        let status = match changes::submit(self.fetch.as_ref(), &service.url, &gens) {
            Ok(status) => status,
            // the service would not start the job at all, and the local diff
            // answers the same question the slow way
            Err(error) => {
                return local(format!(
                    "the service refused extractChanges ({error}), so the whole service was read again and diffed locally"
                ));
            }
        };
        // past the submit the job is the service's own, and a job that fails
        // or never finishes is an error rather than a quiet re-read of
        // everything: only the operator can decide to pay for that
        Ok(DeltaPath::Changes(changes::collect(
            self.fetch.as_ref(),
            &status,
        )?))
    }

    fn extract_inner(
        &self,
        directory: &Path,
        operator: &str,
        previous: Option<Previous>,
    ) -> Result<Extraction, ArcgisError> {
        let service = &self.service;
        let items = verdict::items(service);
        std::fs::create_dir_all(directory).map_err(|source| ArcgisError::Write {
            path: directory.display().to_string(),
            source,
        })?;

        let mut placed: Vec<(Item, Placed)> = Vec::new();
        let mut conversions: Vec<Conversion> = Vec::new();

        // group and raster layers get a report row and no dataset: neither
        // answers /query with features
        let planned: Vec<&Layer> = service
            .layers
            .iter()
            .filter(|layer| layer.queryable())
            .collect();
        // one plan per planned layer, in layer order, so the two walk
        // together by index
        let mut datasets = dataset_plans(
            service,
            &planned,
            operator,
            previous.as_ref(),
            &mut placed,
            &mut conversions,
        );
        // a delta carries feature operations only: the relationship classes
        // were created when the full extraction was loaded, and repeating
        // them here would have the loader create second copies
        let relationships = match &previous {
            None => relationship_classes(service, &planned, &datasets, &mut placed),
            Some(_) => {
                for pairing in verdict::pairings(service) {
                    placed.push((
                        verdict::relationship_item(&pairing),
                        Placed::Left(
                            "the relationship classes were created when the full extraction was loaded, and a delta does not repeat them".into(),
                        ),
                    ));
                }
                Vec::new()
            }
        };

        let mut attachments = Vec::new();
        for (plan_index, layer) in planned.iter().copied().enumerate() {
            // files are named after the dataset, not the layer: dataset names
            // are unique where duplicate layer names were suffixed, and a file
            // per layer name would have the second layer overwrite the first
            let dataset_name = datasets[plan_index].dataset.name.clone();
            let basis = match &previous {
                None => None,
                Some(held) => match delta_basis(held, &dataset_name, layer)? {
                    Ok(basis) => Some(basis),
                    Err(reason) => {
                        // nothing can be diffed for this layer, so no feature
                        // file is written and the plan carries none
                        conversions.push(Conversion {
                            location: layer.name.clone(),
                            kind: ItemKind::FeatureCollection,
                            detail: "no delta computed".into(),
                            destination: None,
                            losses: vec![reason],
                        });
                        if layer.has_attachments {
                            placed.push((
                                verdict::attachment_item(layer),
                                Placed::Left(
                                    "no delta was computed for this layer, so its attachment changes were not carried either; the attachments the full extraction carried stand".into(),
                                ),
                            ));
                        }
                        continue;
                    }
                },
            };
            // what the service said changed on this layer, where it was asked
            let changed = match (&previous, &layer.object_id_field) {
                (Some(held), Some(oid_field)) => match &held.path {
                    DeltaPath::Changes(file) => Some(file.layer(layer.id, oid_field)),
                    DeltaPath::LocalDiff(_) => None,
                },
                _ => None,
            };
            // the attachment edits ride with the extraction they were named by,
            // because carrying them needs the previous extraction as well: an
            // edit says which attachment changed, not where it was loaded
            let attachment_edits: Option<(&Previous, AttachmentEdits)> = match (&previous, &changed)
            {
                (Some(held), Some(changes)) => Some((held, changes.attachments.clone())),
                _ => None,
            };
            let pass = match (basis, changed) {
                (None, _) => Pass::Full,
                (Some(basis), None) => Pass::Diff(basis),
                (Some(basis), Some(changes)) => Pass::Changed {
                    changes,
                    previous: basis,
                },
            };
            let written = write_layer(
                self.fetch.as_ref(),
                &service.url,
                layer,
                &dataset_name,
                service.gdb_version.as_deref(),
                directory,
                pass,
            )?;
            let file = written.file;
            datasets[plan_index].features = file.path.clone();
            conversions.push(Conversion {
                location: layer.name.clone(),
                kind: ItemKind::FeatureCollection,
                detail: match &file.delta {
                    None => format!("{} feature{}", file.features, plural(file.features)),
                    Some(delta) => format!(
                        "{} inserted, {} updated, {} deleted; {} unchanged",
                        delta.inserted, delta.updated, delta.deleted, delta.unchanged
                    ),
                },
                destination: file.path.clone(),
                losses: file.losses,
            });
            if layer.has_attachments {
                match (&previous, &attachment_edits) {
                    (None, _) => {
                        let carried = self.attachments(
                            layer,
                            &dataset_name,
                            &written.minted,
                            directory,
                            operator,
                            &mut attachments,
                        )?;
                        place_attachments(layer, carried, &mut placed, &mut conversions);
                    }
                    // a local diff was never told what changed, so the
                    // attachments are listed again and diffed the way the
                    // features were
                    (Some(held), None) => {
                        let diffed = self.attachment_diff(
                            &AttachmentBasis {
                                layer,
                                dataset: &dataset_name,
                                features: &written.features,
                                global_ids: &written.global_ids,
                                previous: held,
                                directory,
                                operator,
                            },
                            &mut attachments,
                        )?;
                        place_attachment_delta(
                            layer,
                            diffed,
                            AttachmentSource::Listed,
                            &mut placed,
                            &mut conversions,
                        );
                    }
                    (Some(_), Some((held, edits))) => {
                        let carried = self.attachment_delta(
                            &AttachmentBasis {
                                layer,
                                dataset: &dataset_name,
                                features: &written.features,
                                global_ids: &written.global_ids,
                                previous: held,
                                directory,
                                operator,
                            },
                            edits,
                            &mut attachments,
                        )?;
                        place_attachment_delta(
                            layer,
                            carried,
                            AttachmentSource::Named,
                            &mut placed,
                            &mut conversions,
                        );
                    }
                }
            }
        }
        if let Some(held) = &previous {
            // which of the two delta paths ran, and why it was that one
            conversions.push(match &held.path {
                DeltaPath::Changes(_) => Conversion {
                    location: verdict::ROOT.into(),
                    kind: ItemKind::Temporal,
                    detail: "delta read from extractChanges".into(),
                    destination: Some("the delta's feature files".into()),
                    losses: Vec::new(),
                },
                DeltaPath::LocalDiff(reason) => Conversion {
                    location: verdict::ROOT.into(),
                    kind: ItemKind::Temporal,
                    detail: "delta found by reading the service again and diffing it against the previous extraction"
                        .into(),
                    destination: Some("the delta's feature files".into()),
                    losses: vec![reason.clone()],
                },
            });
            // a dataset of the previous extraction the service no longer
            // lists: its features stand in ptolemy, and deleting a whole
            // dataset is a decision for an operator, not a diff
            for plan in &held.sidecar.datasets {
                if !datasets
                    .iter()
                    .any(|current| current.dataset.name == plan.dataset.name)
                {
                    conversions.push(Conversion {
                        location: plan.source_table.clone(),
                        kind: ItemKind::FeatureCollection,
                        detail: "in the previous extraction, not in the service now".into(),
                        destination: None,
                        losses: vec![
                            "the service no longer lists this layer, so no delta was computed; its features stand in ptolemy until someone deletes them deliberately".into(),
                        ],
                    });
                }
            }
        }

        // ptolemy checks a whole delta before its first commit
        let check = match previous {
            None => check_rows(directory, &datasets, &|dataset, _, feature| {
                let plan = datasets.iter().find(|plan| plan.dataset.name == dataset)?;
                feature
                    .properties
                    .get(plan.object_id_field.as_ref()?)?
                    .as_i64()
            })?,
            Some(_) => RowCheck::default(),
        };

        let mut log = ExtractionLog::new(operator);
        // walked in report order, so the log reads down the same list the
        // markdown report does
        for item in &items {
            // consumed as matched: two layers with identical names and
            // metadata make equal items, and each must find its own placement
            match placed.iter().position(|(held, _)| held == item) {
                Some(index) => match placed.remove(index).1 {
                    Placed::At(destination) => log.carried(item, destination),
                    Placed::Left(reason) => log.skipped(item, &reason),
                },
                None => log.skipped(item, left_behind(item.kind)),
            }
        }
        for conversion in conversions {
            match conversion.destination {
                Some(destination) => log.converted(
                    conversion.location,
                    conversion.kind,
                    conversion.detail,
                    destination,
                    conversion.losses,
                ),
                None => log.not_converted(
                    conversion.location,
                    conversion.kind,
                    conversion.detail,
                    conversion.losses.join("; "),
                ),
            }
        }

        check.log(&mut log);

        // the cursor this extraction can be continued from: what the service
        // published at a full read, or what the change file's window ended at
        let gens: BTreeMap<i64, u64> = match &previous {
            None if service.change_tracking => service
                .layer_server_gens
                .iter()
                .map(|held| (held.id, held.server_gen))
                .collect(),
            Some(held) => match &held.path {
                DeltaPath::Changes(file) => file.gens(),
                DeltaPath::LocalDiff(_) => BTreeMap::new(),
            },
            None => BTreeMap::new(),
        };
        let recorded: Vec<RecordedGen> = planned
            .iter()
            .zip(&datasets)
            .filter_map(|(layer, plan)| {
                Some(RecordedGen {
                    dataset: plan.dataset.name.clone(),
                    layer: layer.id,
                    server_gen: *gens.get(&layer.id)?,
                })
            })
            .collect();
        if !recorded.is_empty() {
            changes::write(
                directory,
                &RecordedGens {
                    service: service.url.clone(),
                    layers: recorded,
                },
            )?;
        }

        let sidecar = Sidecar {
            source: self.describe(),
            incremental: previous.is_some(),
            ptolemy_dataset_ids: match &previous {
                Some(held) => held.sidecar.ptolemy_dataset_ids.clone(),
                None => BTreeMap::new(),
            },
            geopackage: None,
            datasets,
            relationships,
            attachments,
            log,
            topology_rules: Vec::new(),
            breaking_rows: check.breaking_rows,
        };
        let sidecar_path = directory.join(SIDECAR_FILE);
        std::fs::write(&sidecar_path, sidecar.to_json() + "\n").map_err(|source| {
            ArcgisError::Write {
                path: sidecar_path.display().to_string(),
                source,
            }
        })?;

        Ok(Extraction {
            directory: directory.to_path_buf(),
            sidecar_path,
            sidecar,
        })
    }
}

/// What became of one row of the report.
enum Placed {
    At(String),
    Left(String),
}

/// A loss the extraction itself took, which no verdict covers.
struct Conversion {
    location: String,
    kind: ItemKind,
    detail: String,
    destination: Option<String>,
    losses: Vec<String>,
}

/// The earlier extraction a delta is measured from, and how.
struct Previous {
    directory: PathBuf,
    sidecar: Sidecar,
    path: DeltaPath,
}

/// Why a delta cannot be the basis of another one, or `None` when it can: it
/// wrote an index of every dataset it lists, which is what says where each row
/// of them landed in ptolemy.
fn unindexed(directory: &Path, sidecar: &Sidecar) -> Option<String> {
    let missing: Vec<&str> = sidecar
        .datasets
        .iter()
        .filter(|plan| !changes::index_path(directory, &plan.dataset.name).exists())
        .map(|plan| plan.dataset.name.as_str())
        .collect();
    if missing.is_empty() {
        return None;
    }
    Some(format!(
        "it holds no {} index for {}, so the feature ids the rest of those datasets were loaded under are not written down anywhere",
        changes::OBJECT_IDS_DIR,
        missing.join(", ")
    ))
}

/// How a delta finds what changed, decided once for the whole run before any
/// layer is read.
enum DeltaPath {
    /// The service named what changed, and this is what it said.
    Changes(ChangeFile),
    /// The whole service is read again and paired with the previous
    /// extraction's feature files, for the reason held here.
    LocalDiff(String),
}

/// Why a thing the inventory judged was not written out, for a row that could
/// have been carried and was not.
fn left_behind(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::EmbeddedResource => {
            "an attachment reaches ptolemy on the feature it belongs to, and this one names no feature this extraction created, so there is nothing to hang it off"
        }
        ItemKind::Styling => {
            "a style in ptolemy hangs off a dataset and this layer became none, so its drawing info had nowhere to go"
        }
        ItemKind::Metadata => {
            "ptolemy takes a metadata record through a route of its own, which this extraction does not use"
        }
        ItemKind::Hierarchy => {
            "ptolemy has no container above a dataset, so there is nothing to create for the grouping itself; each member that holds features became its own dataset"
        }
        ItemKind::RasterOverlay => {
            "verne does not fetch or open the raster, so it is named in the report and nothing was extracted"
        }
        _ => {
            "this extraction writes datasets, domains, subtypes, relationship classes, attribute rules, features and attachments, and nothing else"
        }
    }
}

// ─── Datasets, domains and subtypes ─────────────────────────────────

/// One plan per planned layer, in layer order.
///
/// `previous` decides what happens to the drawing info and the attribute rules: a delta commits
/// feature operations and creates nothing, so the style the full extraction
/// loaded stands and this does not carry it again. Carrying it would put a
/// document in the sidecar that no load reads.
fn dataset_plans(
    service: &crate::Service,
    planned: &[&Layer],
    operator: &str,
    previous: Option<&Previous>,
    placed: &mut Vec<(Item, Placed)>,
    conversions: &mut Vec<Conversion>,
) -> Vec<DatasetPlan> {
    let incremental = previous.is_some();
    let mut plans: Vec<DatasetPlan> = Vec::new();
    for layer in planned.iter().copied() {
        // two layers may share a name across the layer and table lists, and
        // ptolemy datasets are told apart by name
        let mut name = layer.name.clone();
        if plans.iter().any(|plan| plan.dataset.name == name) {
            name = format!("{} {}", layer.name, layer.id);
            conversions.push(Conversion {
                location: layer.name.clone(),
                kind: ItemKind::FeatureCollection,
                detail: format!("dataset created as {name}"),
                destination: Some(format!("dataset {name}")),
                losses: vec![format!(
                    "another layer of this service is already called {}, and ptolemy datasets are told apart by name, so the layer id was appended",
                    layer.name
                )],
            });
        }
        let (geometry_type, dropped) = ptolemy_geometry(layer);
        if !dropped.is_empty() {
            conversions.push(Conversion {
                location: layer.name.clone(),
                kind: ItemKind::FeatureCollection,
                detail: format!("geometry type recorded as {geometry_type}"),
                destination: Some(format!("dataset {name}")),
                losses: dropped,
            });
        }
        placed.push((
            verdict::layer_item(layer),
            Placed::At(format!("dataset {name}")),
        ));
        if let Some(item) = verdict::renderer_item(layer) {
            placed.push((
                item,
                if incremental {
                    Placed::Left(
                        "the drawing info was carried and loaded with the full extraction, and a delta commits feature operations only, so it is not sent again".into(),
                    )
                } else {
                    Placed::At(format!("symbology of {name}"))
                },
            ));
        }
        let domains = domains_of(layer, conversions);
        let subtypes = subtypes_of(layer, &domains, conversions);
        if let Some(item) = verdict::subtype_item(layer) {
            let destination = if subtypes.is_empty() {
                Placed::Left(
                    "every subtype on the layer carries a code ptolemy cannot hold, so there was nothing left to create".into(),
                )
            } else {
                Placed::At(format!("subtypes of {name}"))
            };
            placed.push((item, destination));
        }
        for (domain, users) in verdict::layer_domains(layer) {
            placed.push((
                verdict::domain_item(layer, &domain, &users),
                Placed::At(format!("domains of {name}")),
            ));
        }
        let loaded = previous.map(|held| {
            held.sidecar
                .dataset(&name)
                .map(|plan| plan.attribute_rules.as_slice())
                .unwrap_or_default()
        });
        let attribute_rules =
            attribute_rules_of(service, layer, &name, loaded, placed, conversions);
        let (native_srid, native_crs_wkt) = match original_ref(layer) {
            None => (None, None),
            Some(OriginalRef::Code(code)) => (Some(code), None),
            Some(OriginalRef::Wkt(wkt)) => (None, Some(wkt)),
        };
        plans.push(DatasetPlan {
            source_table: layer.name.clone(),
            layer: None,
            features: None,
            object_id_field: layer.object_id_field.clone(),
            drawing_info: (!incremental).then(|| layer.drawing_info.clone()).flatten(),
            dataset: NewDataset {
                name,
                srid: PTOLEMY_SRID,
                geometry_type: geometry_type.to_string(),
                created_by: operator.to_string(),
                native_srid,
                native_crs_wkt,
                source_catalog_id: layer.catalog_id.clone(),
            },
            schema: columns_of(layer, &domains, conversions),
            domains,
            subtypes,
            attribute_rules,
        });
    }
    plans
}

fn attribute_rules_of(
    service: &crate::Service,
    layer: &Layer,
    dataset: &str,
    loaded: Option<&[NewAttributeRule]>,
    placed: &mut Vec<(Item, Placed)>,
    conversions: &mut Vec<Conversion>,
) -> Vec<NewAttributeRule> {
    let mut carried = Vec::new();
    for judged in verdict::attribute_rules(service, layer) {
        let Some(rule) = judged.carried else {
            continue;
        };
        let destination = match loaded {
            None => Placed::At(format!("attribute rules of {dataset}")),
            Some(loaded) if loaded.contains(&rule) => Placed::Left(
                "the rule was created when the full extraction was loaded, and a delta does not repeat it".into(),
            ),
            Some(_) => Placed::Left(
                "the rule was added or changed in ArcGIS after the full extraction, and a delta carries no rule, so ptolemy still runs the rules of the full extraction; change it there, or extract and load again in full".into(),
            ),
        };
        placed.push((judged.item, destination));
        carried.push(rule);
    }
    let Some(loaded) = loaded else {
        return carried;
    };
    for rule in loaded {
        let still_there = layer.attribute_rules.iter().any(|raw| {
            raw.get("name").and_then(serde_json::Value::as_str) == Some(rule.name.as_str())
        });
        if !still_there {
            conversions.push(Conversion {
                location: layer.name.clone(),
                kind: ItemKind::AttributeSchema,
                detail: format!("attribute rule \"{}\", removed in ArcGIS", rule.name),
                destination: None,
                losses: vec![
                    "a delta removes no rule, so ptolemy still runs it until someone deletes it there".into(),
                ],
            });
        }
    }
    // the rules ptolemy holds, so the next delta is compared with those
    loaded.to_vec()
}

/// ptolemy's name for a layer's geometry, and what calling it that drops.
///
/// A polyline layer is declared multilinestring and a polygon layer
/// multipolygon, which is also how every feature is encoded, so a one-path
/// feature and a three-path one agree with the dataset that holds them.
fn ptolemy_geometry(layer: &Layer) -> (&'static str, Vec<String>) {
    let mut losses = Vec::new();
    if layer.has_z {
        losses.push(
            "the layer carries a Z ordinate and ptolemy's geometry_type names 2D shapes only, so the dataset does not declare it".to_string(),
        );
    }
    if layer.has_m {
        losses.push(
            "the layer carries an M ordinate and ptolemy's geometry_type names 2D shapes only, so the dataset does not declare it".to_string(),
        );
    }
    let name = match layer.geometry_type.as_deref() {
        None => "geometry",
        Some("esriGeometryPoint") => "point",
        Some("esriGeometryMultipoint") => "multipoint",
        Some("esriGeometryPolyline") => "multilinestring",
        Some("esriGeometryPolygon") => "multipolygon",
        Some(other) => {
            losses.push(format!(
                "{other} is a shape ptolemy has no name for, so the dataset is declared as holding any geometry"
            ));
            "geometry"
        }
    };
    (name, losses)
}

/// The layer's columns as ptolemy's dataset schema holds them. This is where
/// a field alias lands, and storing it is the whole of what happens to it.
fn columns_of(
    layer: &Layer,
    domains: &[NewDomain],
    conversions: &mut Vec<Conversion>,
) -> NewSchema {
    let mut fields = Vec::new();
    let mut retyped = Vec::new();
    for field in &layer.fields {
        if field.kind == "esriFieldTypeGeometry" {
            continue;
        }
        let (field_type, approximated) = verdict::schema_field_type(&field.kind);
        if let Some(loss) = approximated {
            retyped.push(loss);
        }
        fields.push(NewField {
            name: field.name.clone(),
            field_type: field_type.to_string(),
            required: !field.nullable,
            alias: field.alias.clone(),
            domain: field
                .domain
                .as_ref()
                .map(|domain| domain.name.clone())
                .filter(|name| {
                    domains
                        .iter()
                        .any(|domain| domain.name == *name && domain.field_type == field_type)
                }),
        });
    }
    if !retyped.is_empty() {
        conversions.push(Conversion {
            location: layer.name.clone(),
            kind: ItemKind::AttributeSchema,
            detail: format!(
                "{} column{} declared as the nearest type ptolemy has",
                retyped.len(),
                plural(retyped.len())
            ),
            destination: Some(format!("schema of {}", layer.name)),
            losses: retyped,
        });
    }
    NewSchema { fields }
}

/// Every distinct domain the layer uses, as the sidecar creates them.
fn domains_of(layer: &Layer, conversions: &mut Vec<Conversion>) -> Vec<NewDomain> {
    let mut out: Vec<NewDomain> = Vec::new();
    for (domain, _) in verdict::layer_domains(layer) {
        // the domain's own row says why ptolemy refuses it
        let Ok(carried) = verdict::carried_domain(layer, &domain) else {
            continue;
        };
        if let (field_type, Some(loss)) =
            verdict::domain_field_type(verdict::domain_field_kind(layer, &domain))
        {
            conversions.push(Conversion {
                location: domain.name.clone(),
                kind: ItemKind::AttributeSchema,
                detail: format!("domain field type recorded as {field_type}"),
                destination: Some(format!("domains of {}", layer.name)),
                losses: vec![loss],
            });
        }
        out.push(carried);
    }
    out
}

fn default_value(layer: &Layer, name: &str, value: &serde_json::Value) -> serde_json::Value {
    let is_date = layer
        .fields
        .iter()
        .any(|field| field.name == name && field.kind == "esriFieldTypeDate");
    match value.as_i64().filter(|_| is_date) {
        Some(millis) => serde_json::Value::from(verdict::date_text(millis)),
        None => value.clone(),
    }
}

fn subtypes_of(
    layer: &Layer,
    domains: &[NewDomain],
    conversions: &mut Vec<Conversion>,
) -> Vec<NewSubtype> {
    let Some(field) = &layer.subtype_field else {
        return Vec::new();
    };
    let mut subtypes = Vec::new();
    for subtype in &layer.subtypes {
        // ptolemy keys a subtype on an integer, so a code that is not one has
        // nothing to be written as
        let code = subtype
            .code
            .as_i64()
            .and_then(|code| i32::try_from(code).ok());
        let Some(code) = code else {
            conversions.push(Conversion {
                location: layer.name.clone(),
                kind: ItemKind::AttributeSchema,
                detail: format!(
                    "subtype \"{}\" with code {}",
                    subtype.name,
                    text(&subtype.code)
                ),
                destination: Some(format!("subtypes of {}", layer.name)),
                losses: vec![format!(
                    "ptolemy's subtype code is an integer and this one is {}, so the subtype was not written",
                    text(&subtype.code)
                )],
            });
            continue;
        };
        subtypes.push(NewSubtype {
            subtype_field: field.clone(),
            name: subtype.name.clone(),
            code,
            is_default: layer
                .default_subtype_code
                .as_ref()
                .and_then(serde_json::Value::as_i64)
                == Some(i64::from(code)),
            default_values: subtype
                .default_values
                .iter()
                .map(|(name, value)| (name.clone(), default_value(layer, name, value)))
                .collect(),
            domain_assignments: subtype
                .domains
                .iter()
                .filter(|(_, domain)| domains.iter().any(|held| held.name == domain.name))
                .map(|(field, domain)| (field.clone(), domain.name.clone()))
                .collect(),
        });
    }
    subtypes
}

// ─── Relationship classes ───────────────────────────────────────────

fn relationship_classes(
    service: &crate::Service,
    planned: &[&Layer],
    plans: &[DatasetPlan],
    placed: &mut Vec<(Item, Placed)>,
) -> Vec<NewRelationship> {
    // the class names ptolemy datasets, which are the plans' names, not the
    // layers': the two differ where a duplicate layer name was suffixed
    let names: BTreeMap<i64, &str> = planned
        .iter()
        .zip(plans)
        .map(|(layer, plan)| (layer.id, plan.dataset.name.as_str()))
        .collect();
    let mut classes = Vec::new();
    for pairing in verdict::pairings(service) {
        let item = verdict::relationship_item(&pairing);
        match new_relationship(&pairing, &names) {
            Ok(class) => {
                placed.push((
                    item,
                    Placed::At(format!("relationship class {}", class.name)),
                ));
                classes.push(class);
            }
            Err(reason) => placed.push((item, Placed::Left(reason))),
        }
    }
    classes
}

fn new_relationship(
    pairing: &Pairing<'_>,
    names: &BTreeMap<i64, &str>,
) -> Result<NewRelationship, String> {
    let origin = pairing.origin;
    let Some((destination_layer, destination)) = &pairing.destination else {
        return Err(format!(
            "{} relates to table id {}, which is not among the layers verne was pointed at, and a relationship class in ptolemy names two dataset ids",
            origin.name, origin.related_table_id
        ));
    };
    let cardinality = match origin.cardinality.as_str() {
        "esriRelCardinalityOneToOne" => "one_to_one",
        "esriRelCardinalityOneToMany" => "one_to_many",
        "esriRelCardinalityManyToMany" => "many_to_many",
        other => {
            return Err(format!(
                "the service states the cardinality as \"{other}\", which verne does not know, and guessing one would misstate the class"
            ));
        }
    };
    // the key ptolemy wants is the one on the destination side that holds the
    // origin's key, which is what the destination end's keyField names
    let key = destination.key_field.clone().ok_or_else(|| {
        format!(
            "{} names no key field on its destination side, and ptolemy's class is keyed on one",
            origin.name
        )
    })?;
    Ok(NewRelationship {
        name: origin.name.clone(),
        origin_dataset: names
            .get(&pairing.origin_layer.id)
            .unwrap_or(&pairing.origin_layer.name.as_str())
            .to_string(),
        destination_dataset: names
            .get(&destination_layer.id)
            .unwrap_or(&destination_layer.name.as_str())
            .to_string(),
        origin_foreign_key: key,
        cardinality: cardinality.to_string(),
        // the REST layer description carries no labels, and the report says so
        forward_label: String::new(),
        backward_label: String::new(),
        is_composite: origin.composite,
    })
}

// ─── Features ───────────────────────────────────────────────────────

/// How one layer's rows are read and what they are compared against.
enum Pass {
    /// Every row of the layer, and every row is an insert.
    Full,
    /// Every row again, paired with the previous extraction by object id.
    Diff(PrevFeatures),
    /// Only the object ids the service said changed, paired the same way.
    Changed {
        changes: LayerChanges,
        previous: PrevFeatures,
    },
}

/// What writing one layer's features came to, and what the attachments hanging
/// off them need to know about it.
struct WrittenLayer {
    file: FeatureFile,
    /// Object id to the feature id minted for it, for the attachments of a full
    /// extraction. Only the rows that were inserted, which on a full pass is
    /// all of them.
    minted: BTreeMap<String, String>,
    /// Object id to the feature id ptolemy holds the row under once this delta
    /// is loaded, which is the basis with this pass's operations applied to it.
    /// Empty on a full pass, which has no basis and hangs its attachments off
    /// `minted` instead.
    features: BTreeMap<String, String>,
    /// Global id to object id for every row this pass fetched, which is how the
    /// parent of an added attachment is found without asking the service again.
    global_ids: BTreeMap<String, String>,
}

/// What writing one layer's features came to.
struct FeatureFile {
    path: Option<String>,
    features: usize,
    losses: Vec<String>,
    /// The operation counts when the layer was diffed rather than dumped.
    delta: Option<Delta>,
}

/// What one layer's delta came to. Unchanged features are counted rather
/// than written: the count is the proof the diff saw them.
struct Delta {
    inserted: usize,
    updated: usize,
    deleted: usize,
    unchanged: usize,
}

/// One layer of the previous extraction, keyed for diffing: object id to the
/// feature id that extraction minted and a hash of what it wrote.
struct PrevFeatures {
    map: BTreeMap<String, (String, u64)>,
    /// What reading the previous file already lost, carried into the layer's
    /// loss lines.
    losses: Vec<String>,
}

/// What decides changed from unchanged: the working geometry and the
/// properties, as the feature file holds them. The original is left out
/// because it is derived from the same geometry by the same service. A
/// collision reads a changed feature as unchanged, at one-in-2^64 per pair.
fn feature_hash(
    geometry_wkb_hex: &str,
    properties: &serde_json::Map<String, serde_json::Value>,
) -> u64 {
    // the properties are a BTreeMap, so one order of keys serialises them
    let properties =
        serde_json::to_string(properties).expect("properties hold only serialisable values");
    fnv1a(&[geometry_wkb_hex.as_bytes(), properties.as_bytes()])
}

/// The previous extraction's state of one layer, or the reason no delta can
/// be computed for it, which becomes the log's account. The outer error is a
/// previous feature file that cannot be read at all, which fails the
/// extraction rather than shrugging.
fn delta_basis(
    previous: &Previous,
    dataset_name: &str,
    layer: &Layer,
) -> Result<Result<PrevFeatures, String>, ArcgisError> {
    let Some(plan) = previous.sidecar.dataset(dataset_name) else {
        return Ok(Err(format!(
            "{dataset_name} is not in the previous extraction, so there is nothing to diff against; a full extract and load creates it"
        )));
    };
    let Some(oid_field) = plan.object_id_field.as_deref() else {
        return Ok(Err(
            "the previous extraction recorded no object id field, so its features cannot be paired with the service's and no delta was computed".into(),
        ));
    };
    if layer.object_id_field.is_none() {
        return Ok(Err(
            "the layer names no object id field now, so the current features cannot be paired with the previous extraction's".into(),
        ));
    }
    let mut basis = PrevFeatures {
        map: BTreeMap::new(),
        losses: Vec::new(),
    };
    // a delta's feature files hold only the rows that delta touched, so what
    // pairs a chain is the index it wrote down instead. extract_since refuses
    // a delta that has none, so reaching here means there is one.
    if previous.sidecar.incremental {
        for row in changes::read_index(&previous.directory, dataset_name)? {
            basis.map.insert(row.oid, (row.feature_id, row.hash));
        }
        return Ok(Ok(basis));
    }
    let Some(relative) = &plan.features else {
        // the previous extraction wrote no features, so everything is new
        return Ok(Ok(basis));
    };
    let path = previous.directory.join(relative);
    let file = std::fs::File::open(&path).map_err(|source| ArcgisError::Read {
        path: path.display().to_string(),
        source,
    })?;
    use std::io::BufRead;
    let mut unkeyed = 0usize;
    for (index, line) in std::io::BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|source| ArcgisError::Read {
            path: path.display().to_string(),
            source,
        })?;
        if line.trim().is_empty() {
            continue;
        }
        let feature: NewFeature =
            serde_json::from_str(&line).map_err(|error| ArcgisError::BadPrevious {
                path: path.display().to_string(),
                message: format!("line {}: {error}", index + 1),
            })?;
        let Some(oid) = feature.properties.get(oid_field) else {
            unkeyed += 1;
            continue;
        };
        basis.map.insert(
            text(oid),
            (
                feature.feature_id.clone(),
                feature_hash(&feature.geometry_wkb_hex, &feature.properties),
            ),
        );
    }
    if unkeyed > 0 {
        basis.losses.push(format!(
            "{unkeyed} feature{} of the previous extraction carry no {oid_field} value, so the delta cannot see {}: each old copy stands, and the same row can come back as a fresh insert",
            plural(unkeyed),
            if unkeyed == 1 { "it" } else { "them" }
        ));
    }
    Ok(Ok(basis))
}

/// What one layer's rows came to.
#[derive(Default)]
struct Tally {
    read: usize,
    written: usize,
    shapeless: usize,
    unwritable: usize,
    oversized: usize,
    largest: usize,
    /// The delta's split of the rows; all zero on a full extraction.
    inserted: usize,
    updated: usize,
    deleted: usize,
    unchanged: usize,
    /// Rows a diff could not pair because the object id field held nothing.
    unkeyed: usize,
    /// Vertices whose declared Z or M was missing and written as zero.
    nulled_ordinates: usize,
    /// Rows whose untransformed original did not come back from the second
    /// pass, so their inserts carry the working copy alone.
    no_native: usize,
}

/// How a transformed layer's original reference is said to ptolemy: by EPSG
/// code when one names it, or by the WKT definition when only that does.
enum OriginalRef {
    Code(i32),
    Wkt(String),
}

/// Whether this layer's features get a second, untransformed fetch, and how
/// the original's reference would be declared. None when there is nothing to
/// fetch: a table, a layer already in 4326, or a reference verne cannot state,
/// where a fetched original could not be declared to ptolemy anyway.
fn original_ref(layer: &Layer) -> Option<OriginalRef> {
    layer.geometry_type.as_ref()?;
    match (layer.wkid, &layer.crs_wkt) {
        (Some(4326), _) => None,
        // wkids below 33000 are EPSG codes; from there up they are Esri's own
        // authority, which ptolemy's native_srid cannot name
        (Some(code), _) if code < 33000 => Some(OriginalRef::Code(code)),
        (_, Some(wkt)) => Some(OriginalRef::Wkt(wkt.clone())),
        _ => None,
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPage {
    #[serde(default)]
    features: Vec<RawFeature>,
    #[serde(default)]
    exceeded_transfer_limit: bool,
    #[serde(default)]
    has_z: bool,
    #[serde(default)]
    has_m: bool,
}

#[derive(serde::Deserialize)]
struct RawFeature {
    #[serde(default)]
    attributes: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    geometry: Option<serde_json::Value>,
}

/// One layer's features as commit operations, and the object id of every
/// feature that was written, keyed for the attachments that hang off them.
///
/// On a full pass every row is an insert. On either delta pass the row's
/// object id decides: unknown ids are inserts, known ids are updates when the
/// hash says they changed and a count when it says they did not.
///
/// What counts as a delete is the one thing the two delta passes part over. A
/// local diff sees the whole current state, so whatever is left of the
/// previous extraction at the end vanished from the service. A change pass
/// sees only what it asked for, so a delete is one the service named, and one
/// it named that the previous extraction never held is counted and dropped.
///
/// A change pass also writes the dataset's object id index, which is the basis
/// it was given with every operation it wrote applied to it.
fn write_layer(
    fetch: &dyn Fetch,
    url: &str,
    layer: &Layer,
    dataset: &str,
    gdb_version: Option<&str>,
    directory: &Path,
    pass: Pass,
) -> Result<WrittenLayer, ArcgisError> {
    let relative = format!("{FEATURES_DIR}/{}.ndjson", dataset_file_name(dataset));
    let path = directory.join(&relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ArcgisError::Write {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let file = std::fs::File::create(&path).map_err(|source| ArcgisError::Write {
        path: path.display().to_string(),
        source,
    })?;
    use std::io::Write;
    let mut out = std::io::BufWriter::new(file);

    // the columns whose values are read, with the ptolemy type each was
    // declared as, so a value cannot arrive as a type the schema says it is not
    let readable: Vec<(&str, &str, &'static str)> = layer
        .fields
        .iter()
        .filter(|field| verdict::carries_values(field))
        .filter(|field| field.kind != "esriFieldTypeGeometry")
        .map(|field| {
            (
                field.name.as_str(),
                field.kind.as_str(),
                verdict::schema_field_type(&field.kind).0,
            )
        })
        .collect();

    let mut minted = BTreeMap::new();
    let mut global_ids = BTreeMap::new();
    let mut tally = Tally::default();
    let mut losses = Vec::new();
    let (mut previous, changed) = match pass {
        Pass::Full => (None, None),
        Pass::Diff(previous) => (Some(previous), None),
        Pass::Changed { changes, previous } => (Some(previous), Some(changes)),
    };
    let diffed = previous.is_some();
    if let Some(prev) = &mut previous {
        losses.append(&mut prev.losses);
    }
    let page_size = layer.max_record_count.unwrap_or(DEFAULT_PAGE);
    let route = format!("{url}/{}/query", layer.id);
    // the original is only fetchable when there is an object id to pair the
    // two passes on; without one the pairing would be a guess
    let original = match (original_ref(layer), &layer.object_id_field) {
        (Some(original), Some(_)) => Some(original),
        (Some(_), None) => {
            losses.push(
                "the layer names no object id field, so the untransformed originals could not be paired with the features and none were fetched".to_string(),
            );
            None
        }
        (None, _) => None,
    };
    // the change pass asks for the ids the service named, in batches the size
    // of a page it would have answered anyway
    let batch_size = usize::try_from(page_size).unwrap_or(usize::MAX).max(1);
    let mut batches = changed
        .as_ref()
        .map(|changes| {
            changes
                .touched
                .chunks(batch_size)
                .map(<[String]>::to_vec)
                .collect::<Vec<Vec<String>>>()
        })
        .unwrap_or_default()
        .into_iter();
    let mut paging = Paging::default();
    // the basis with every op this pass writes applied to it, which is where
    // each row of the layer stands in ptolemy once the delta is loaded. a change
    // pass leaves it behind as the dataset's object id index, because the
    // feature file it writes cannot say where the rows it did not touch landed;
    // a local diff keeps it to hang the attachments off
    let mut index = previous.as_ref().map(|prev| prev.map.clone());
    loop {
        let page = match &changed {
            None => match paging.next(fetch, &route, layer, gdb_version, &mut losses)? {
                Some(page) => page,
                None => break,
            },
            Some(_) => match batches.next() {
                Some(batch) => changed_page(fetch, &route, layer, gdb_version, &batch)?,
                None => break,
            },
        };

        // the same rows again, untransformed, asked for by the object ids this
        // page just delivered so an edit mid-extraction cannot skew the pairing
        let natives = match &original {
            Some(_) => native_page(fetch, &route, layer, gdb_version, &page, &mut tally)?,
            None => BTreeMap::new(),
        };

        for feature in &page.features {
            tally.read += 1;
            let geometry = match (&layer.geometry_type, &feature.geometry) {
                (None, _) => EMPTY_GEOMETRY.to_string(),
                (Some(_), None) => {
                    tally.shapeless += 1;
                    EMPTY_GEOMETRY.to_string()
                }
                (Some(kind), Some(value)) => {
                    match esri_geometry(
                        kind,
                        value,
                        layer.has_z || page.has_z,
                        layer.has_m || page.has_m,
                        &mut tally,
                    ) {
                        Some(shape) => shape.wkb_hex(),
                        None => {
                            tally.unwritable += 1;
                            EMPTY_GEOMETRY.to_string()
                        }
                    }
                }
            };
            let mut properties = serde_json::Map::new();
            for (name, esri, declared) in &readable {
                if let Some(value) = json_value(&feature.attributes, name, esri, declared) {
                    properties.insert((*name).to_string(), value);
                }
            }
            let native = original.as_ref().and_then(|_| {
                let oid = layer
                    .object_id_field
                    .as_ref()
                    .and_then(|name| feature.attributes.get(name))?;
                natives.get(&text(oid))
            });
            if original.is_some() && feature.geometry.is_some() && native.is_none() {
                tally.no_native += 1;
            }
            let (native_hex, native_srid, native_crs_wkt) = match (native, &original) {
                (Some(hex), Some(OriginalRef::Code(code))) => {
                    (Some(hex.clone()), Some(*code), None)
                }
                (Some(hex), Some(OriginalRef::Wkt(wkt))) => {
                    (Some(hex.clone()), None, Some(wkt.clone()))
                }
                _ => (None, None, None),
            };
            let insert = |geometry: String, properties| {
                FeatureOp::Insert(NewFeature {
                    feature_id: uuid::Uuid::now_v7().to_string(),
                    geometry_wkb_hex: geometry,
                    properties,
                    native_geometry_wkb_hex: native_hex.clone(),
                    native_srid,
                    native_crs_wkt: native_crs_wkt.clone(),
                })
            };
            // pairing is by object id; a row without one cannot be told apart
            // from any other, so it is counted out
            let oid = layer
                .object_id_field
                .as_ref()
                .and_then(|name| feature.attributes.get(name))
                .map(text);
            // recorded before any of the paths that skip a row, because a row
            // this delta left alone is still the parent an attachment edit can
            // name
            if let (Some(field), Some(oid)) = (&layer.global_id_field, &oid)
                && let Some(value) = feature.attributes.get(field)
            {
                global_ids.insert(text(value), oid.clone());
            }
            // the hash decides changed from unchanged and is also what the
            // index writes down, so it is taken once per row and only where a
            // delta is what is being written
            let hash = diffed.then(|| feature_hash(&geometry, &properties));
            let op = match &mut previous {
                None => insert(geometry, properties),
                Some(prev) => {
                    let Some(oid) = &oid else {
                        tally.unkeyed += 1;
                        continue;
                    };
                    // consumed as matched, so what is left at the end is
                    // exactly what vanished from the service
                    match prev.map.remove(oid) {
                        None => insert(geometry, properties),
                        Some((_, held)) if hash == Some(held) => {
                            tally.unchanged += 1;
                            continue;
                        }
                        Some((feature_id, _)) => FeatureOp::Update(UpdateFeature {
                            feature_id,
                            geometry_wkb_hex: Some(geometry),
                            properties: Some(properties),
                            native_geometry_wkb_hex: native_hex.clone(),
                            native_srid,
                            native_crs_wkt: native_crs_wkt.clone(),
                        }),
                    }
                }
            };
            let line =
                serde_json::to_string(&op).expect("a feature holds only serialisable values");
            // a feature ptolemy would refuse is not written: it would fail the
            // batch it landed in and take the rest of the layer with it
            if line.len() > MAX_FEATURE_BYTES {
                tally.oversized += 1;
                tally.largest = tally.largest.max(line.len());
                continue;
            }
            if layer.has_attachments
                && let FeatureOp::Insert(held) = &op
                && let Some(oid) = &oid
            {
                minted.insert(oid.clone(), held.feature_id.clone());
            }
            writeln!(out, "{line}").map_err(|source| ArcgisError::Write {
                path: path.display().to_string(),
                source,
            })?;
            tally.written += 1;
            if diffed {
                match &op {
                    FeatureOp::Insert(_) => tally.inserted += 1,
                    FeatureOp::Update(_) => tally.updated += 1,
                    FeatureOp::Delete(_) => {}
                }
            }
            // the op was written, so this is what ptolemy holds the row as once
            // the delta is loaded. a row skipped anywhere above never reaches
            // here, and the index keeps saying what it said before
            if let Some(index) = &mut index
                && let (Some(oid), Some(hash)) = (&oid, hash)
            {
                index.insert(oid.clone(), (op_feature_id(&op).to_string(), hash));
            }
        }
    }
    if let Some(mut prev) = previous {
        // on a local diff, whatever the current state never answered for
        // vanished from the service; on a change pass only the ids the service
        // named as deleted are gone, and the rest of the previous extraction
        // was never asked about
        let deletes: Vec<String> = match &changed {
            None if paging.truncated => {
                if !prev.map.is_empty() {
                    losses.push(format!(
                        "{} feature{} of the previous extraction {} not in the part of the layer that was read, so no deletes were written for this layer",
                        prev.map.len(),
                        plural(prev.map.len()),
                        if prev.map.len() == 1 { "is" } else { "are" }
                    ));
                }
                Vec::new()
            }
            None => prev.map.keys().cloned().collect(),
            Some(changes) => changes.deleted.clone(),
        };
        let mut unknown = 0usize;
        for oid in deletes {
            let Some((feature_id, _)) = prev.map.remove(&oid) else {
                unknown += 1;
                continue;
            };
            let line = serde_json::to_string(&FeatureOp::Delete(DeleteFeature { feature_id }))
                .expect("a delete holds only serialisable values");
            writeln!(out, "{line}").map_err(|source| ArcgisError::Write {
                path: path.display().to_string(),
                source,
            })?;
            tally.written += 1;
            tally.deleted += 1;
            if let Some(index) = &mut index {
                index.remove(&oid);
            }
        }
        if unknown > 0 {
            losses.push(format!(
                "the service says {unknown} object id{} {} deleted, and the previous extraction holds no feature for {}, so nothing was written to delete",
                plural(unknown),
                if unknown == 1 { "was" } else { "were" },
                if unknown == 1 { "it" } else { "them" }
            ));
        }
    }
    out.flush().map_err(|source| ArcgisError::Write {
        path: path.display().to_string(),
        source,
    })?;
    // only a change pass writes it down: a delta found by a local diff is
    // refused as the basis of another one, so an index beside that delta would
    // be a file nothing reads
    if let (Some(index), Some(_)) = (&index, &changed) {
        changes::write_index(directory, dataset, index)?;
    }

    losses.extend(feature_losses(layer, original.as_ref(), &tally));
    Ok(WrittenLayer {
        file: FeatureFile {
            path: Some(relative),
            features: tally.written,
            losses,
            delta: diffed.then_some(Delta {
                inserted: tally.inserted,
                updated: tally.updated,
                deleted: tally.deleted,
                unchanged: tally.unchanged,
            }),
        },
        minted,
        features: index
            .map(|held| {
                held.into_iter()
                    .map(|(oid, (feature_id, _))| (oid, feature_id))
                    .collect()
            })
            .unwrap_or_default(),
        global_ids,
    })
}

/// The feature an operation is of, which is one field under three names.
fn op_feature_id(op: &FeatureOp) -> &str {
    match op {
        FeatureOp::Insert(held) => &held.feature_id,
        FeatureOp::Update(held) => &held.feature_id,
        FeatureOp::Delete(held) => &held.feature_id,
    }
}

/// The parameters every feature query shares: the columns, the geometry as
/// ptolemy wants it, and the named version when the operator gave one.
fn shape_params(layer: &Layer, gdb_version: Option<&str>) -> Vec<(&'static str, String)> {
    let mut params: Vec<(&str, String)> = vec![("outFields", "*".to_string())];
    if let Some(version) = gdb_version {
        params.push(("gdbVersion", version.to_string()));
    }
    if layer.geometry_type.is_some() {
        params.push(("returnGeometry", "true".to_string()));
        params.push(("outSR", PTOLEMY_SRID.to_string()));
        if layer.has_z {
            params.push(("returnZ", "true".to_string()));
        }
        if layer.has_m {
            params.push(("returnM", "true".to_string()));
        }
    } else {
        params.push(("returnGeometry", "false".to_string()));
    }
    params
}

/// Where the full pass has got to: the offset the next page starts at, how
/// many empty pages with the transfer limit still up have gone by, whether
/// the service has said it has no more, and whether it has rows it never sent.
#[derive(Default)]
struct Paging {
    offset: u64,
    empty: u32,
    done: bool,
    truncated: bool,
}

impl Paging {
    /// The next page of the layer, or `None` when the layer is exhausted. An
    /// empty page with `exceededTransferLimit` still set is stepped over,
    /// which the docs allow, but not forever.
    fn next(
        &mut self,
        fetch: &dyn Fetch,
        route: &str,
        layer: &Layer,
        gdb_version: Option<&str>,
        losses: &mut Vec<String>,
    ) -> Result<Option<RawPage>, ArcgisError> {
        if self.done {
            return Ok(None);
        }
        let page_size = layer.max_record_count.unwrap_or(DEFAULT_PAGE);
        loop {
            let mut params = shape_params(layer, gdb_version);
            params.push(("where", "1=1".to_string()));
            if layer.supports_pagination {
                params.push(("resultOffset", self.offset.to_string()));
                params.push(("resultRecordCount", page_size.to_string()));
                if let Some(oid) = &layer.object_id_field {
                    params.push(("orderByFields", oid.clone()));
                }
            }
            let value = json(fetch, route, &params)?;
            let page: RawPage =
                serde_json::from_value(value).map_err(|error| ArcgisError::BadShape {
                    route: route.to_string(),
                    message: error.to_string(),
                })?;
            if page.features.is_empty() {
                if page.exceeded_transfer_limit && layer.supports_pagination {
                    self.empty += 1;
                    self.offset += page_size;
                    if self.empty >= 3 {
                        losses.push(
                            "the service kept answering empty pages with exceededTransferLimit still set, so the extraction stopped asking; features past that point were not fetched".to_string(),
                        );
                        self.truncated = true;
                        return Ok(None);
                    }
                    continue;
                }
                return Ok(None);
            }
            self.empty = 0;
            self.offset += page.features.len() as u64;
            if !page.exceeded_transfer_limit {
                self.done = true;
            } else if !layer.supports_pagination {
                losses.push(format!(
                    "the service answers at most {} record{} at a time and does not support pagination, so only the first page was fetched and the rest of the layer is not in the extraction",
                    page.features.len(),
                    plural(page.features.len())
                ));
                self.done = true;
                self.truncated = true;
            }
            return Ok(Some(page));
        }
    }
}

/// One batch of the object ids a change file named, read the same way a page
/// is. A POST because a thousand object ids do not fit in a URL, and no
/// `where`: the id list is the whole of what is asked for.
fn changed_page(
    fetch: &dyn Fetch,
    route: &str,
    layer: &Layer,
    gdb_version: Option<&str>,
    oids: &[String],
) -> Result<RawPage, ArcgisError> {
    let mut params = shape_params(layer, gdb_version);
    params.push(("objectIds", oids.join(",")));
    let value = json_post(fetch, route, &params)?;
    serde_json::from_value(value).map_err(|error| ArcgisError::BadShape {
        route: route.to_string(),
        message: error.to_string(),
    })
}

/// One page's rows again, untransformed: a POST of the page's object ids with
/// no `outSR`, so the service answers in the layer's own reference. A POST
/// because a thousand object ids do not fit in a URL. Keyed by object id, and
/// a row that comes back without one, or with a shape verne cannot encode, is
/// simply not in the map: the caller counts the features that end up bare.
fn native_page(
    fetch: &dyn Fetch,
    route: &str,
    layer: &Layer,
    gdb_version: Option<&str>,
    page: &RawPage,
    tally: &mut Tally,
) -> Result<BTreeMap<String, String>, ArcgisError> {
    let Some(oid_field) = layer.object_id_field.as_deref() else {
        return Ok(BTreeMap::new());
    };
    let oids: Vec<String> = page
        .features
        .iter()
        .filter_map(|feature| feature.attributes.get(oid_field))
        .map(text)
        .collect();
    if oids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut params: Vec<(&str, String)> = vec![
        ("objectIds", oids.join(",")),
        ("outFields", oid_field.to_string()),
        ("returnGeometry", "true".to_string()),
    ];
    if let Some(version) = gdb_version {
        params.push(("gdbVersion", version.to_string()));
    }
    if layer.has_z {
        params.push(("returnZ", "true".to_string()));
    }
    if layer.has_m {
        params.push(("returnM", "true".to_string()));
    }
    let value = json_post(fetch, route, &params)?;
    let natives: RawPage =
        serde_json::from_value(value).map_err(|error| ArcgisError::BadShape {
            route: route.to_string(),
            message: error.to_string(),
        })?;
    let mut out = BTreeMap::new();
    for feature in &natives.features {
        let (Some(oid), Some(kind), Some(value)) = (
            feature.attributes.get(oid_field),
            &layer.geometry_type,
            &feature.geometry,
        ) else {
            continue;
        };
        if let Some(shape) = esri_geometry(
            kind,
            value,
            layer.has_z || natives.has_z,
            layer.has_m || natives.has_m,
            tally,
        ) {
            out.insert(text(oid), shape.wkb_hex());
        }
    }
    Ok(out)
}

/// What reading the rows found, which is the part no verdict can know.
fn feature_losses(layer: &Layer, original: Option<&OriginalRef>, tally: &Tally) -> Vec<String> {
    let mut losses = Vec::new();
    if layer.geometry_type.is_some() && layer.wkid != Some(4326) {
        losses.push(match (original, layer.wkid) {
            (Some(OriginalRef::Code(code)), _) => format!(
                "every geometry here was asked for in EPSG:{PTOLEMY_SRID} and the service transformed it out of EPSG:{code} itself; verne does no coordinate arithmetic and cannot say which datum transformation the service chose. the coordinates as the service stores them were fetched in a second pass, paired by object id, and ride on each insert as EPSG:{code}, which ptolemy keeps beside the working copy"
            ),
            (Some(OriginalRef::Wkt(_)), _) => format!(
                "every geometry here was asked for in EPSG:{PTOLEMY_SRID} and the service transformed it itself; no single EPSG code names the layer's reference, so the coordinates as stored were fetched in a second pass and ride on each insert with the reference's WKT definition, which ptolemy keeps beside the working copy"
            ),
            (None, Some(code)) => format!(
                "every geometry here was asked for in EPSG:{PTOLEMY_SRID} and the service transformed it out of wkid {code} itself; {code} is Esri's own authority rather than an EPSG code and the layer states no WKT for it, so the original could not be declared to ptolemy and was not fetched, and the layer's own reference lives on only in the service"
            ),
            (None, None) => format!(
                "every geometry here was asked for in EPSG:{PTOLEMY_SRID} and the layer states no readable reference of its own, so what the service transformed out of is not written down"
            ),
        });
    }
    if tally.no_native > 0 {
        losses.push(format!(
            "the untransformed original of {} did not come back from the second pass, so those inserts carry the working copy alone",
            of_rows(tally.no_native, tally.read)
        ));
    }
    if layer.supports_pagination && layer.object_id_field.is_none() {
        losses.push(
            "the layer names no object id field, so the pages were fetched without a stable order and an edit made during the extraction can repeat or drop a row".to_string(),
        );
    }
    if tally.unkeyed > 0 {
        losses.push(format!(
            "{} carry no value in the object id field, so they could not be paired with the previous extraction and are not in the delta",
            of_rows(tally.unkeyed, tally.read)
        ));
    }
    if tally.shapeless > 0 {
        losses.push(format!(
            "no geometry on {}, and ptolemy's insert has no way to say so that is not also how a deletion reads, so each was written as an empty geometry collection",
            of_rows(tally.shapeless, tally.read)
        ));
    }
    if tally.unwritable > 0 {
        losses.push(format!(
            "the geometry of {} was not in a shape verne could encode, so each was written with an empty geometry collection in its place",
            of_rows(tally.unwritable, tally.read)
        ));
    }
    if tally.nulled_ordinates > 0 {
        losses.push(format!(
            "{} declared Z or M ordinate{} arrived null and {} written as zero, because WKB has no way to leave one out of a vertex",
            tally.nulled_ordinates,
            plural(tally.nulled_ordinates),
            if tally.nulled_ordinates == 1 { "was" } else { "were" }
        ));
    }
    if tally.oversized > 0 {
        losses.push(format!(
            "an insert bigger than the {MAX_FEATURE_BYTES} bytes ptolemy takes in a request on {}, {}, so they are not in the feature file and no load will create them; unlike a file extraction there is no GeoPackage keeping them, only the service itself",
            of_rows(tally.oversized, tally.read),
            if tally.oversized == 1 {
                format!("which is {} bytes", tally.largest)
            } else {
                format!("the largest {} bytes", tally.largest)
            }
        ));
    }
    losses
}

/// "3 of the 40 rows", as a noun phrase with no verb after it.
fn of_rows(some: usize, all: usize) -> String {
    match (some, all) {
        (_, 1) => "the one row".to_string(),
        (some, all) if some == all => format!("all {all} rows"),
        (some, all) => format!("{some} of the {all} rows"),
    }
}

/// One attribute as JSON, in the type the schema declared the column as.
///
/// A value that will not fit the declared type is left out rather than sent
/// as something else: ptolemy validates a commit against the schema. The one
/// rewrite is a Date, which arrives as epoch milliseconds and is written as
/// the RFC 3339 text ptolemy's date type is.
fn json_value(
    attributes: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    esri: &str,
    declared: &str,
) -> Option<serde_json::Value> {
    let value = attributes.get(name)?;
    // arcade in ptolemy raises on a property the feature does not have
    if value.is_null() {
        return Some(serde_json::Value::Null);
    }
    let value = match (esri, value) {
        ("esriFieldTypeDate", serde_json::Value::Number(number)) => {
            serde_json::Value::String(verdict::date_text(number.as_i64()?)?)
        }
        _ => value.clone(),
    };
    let fits = match declared {
        "string" | "date" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "float" => value.is_number(),
        _ => false,
    };
    fits.then_some(value)
}

/// A feature's geometry out of the response JSON. `None` is a shape verne
/// could not encode, which the caller counts rather than drops silently.
fn esri_geometry(
    kind: &str,
    value: &serde_json::Value,
    has_z: bool,
    has_m: bool,
    tally: &mut Tally,
) -> Option<EsriGeometry> {
    // a geometry can carry its own flags; the layer's stand when it does not
    let has_z = value
        .get("hasZ")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(has_z);
    let has_m = value
        .get("hasM")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(has_m);
    match kind {
        "esriGeometryPoint" => {
            let x = value.get("x").and_then(serde_json::Value::as_f64)?;
            let y = value.get("y").and_then(serde_json::Value::as_f64)?;
            Some(EsriGeometry::Point(Position {
                x,
                y,
                z: value.get("z").and_then(serde_json::Value::as_f64),
                m: value.get("m").and_then(serde_json::Value::as_f64),
            }))
        }
        "esriGeometryMultipoint" => {
            let points = value.get("points")?.as_array()?;
            let positions = points
                .iter()
                .map(|held| position(held, has_z, has_m, tally))
                .collect::<Option<Vec<Position>>>()?;
            Some(EsriGeometry::Multipoint(positions))
        }
        "esriGeometryPolyline" => Some(EsriGeometry::Polyline(paths(
            value.get("paths")?.as_array()?,
            has_z,
            has_m,
            tally,
        )?)),
        "esriGeometryPolygon" => Some(EsriGeometry::Polygon(paths(
            value.get("rings")?.as_array()?,
            has_z,
            has_m,
            tally,
        )?)),
        _ => None,
    }
}

fn paths(
    raw: &[serde_json::Value],
    has_z: bool,
    has_m: bool,
    tally: &mut Tally,
) -> Option<Vec<Vec<Position>>> {
    raw.iter()
        .map(|path| {
            path.as_array()?
                .iter()
                .map(|held| position(held, has_z, has_m, tally))
                .collect::<Option<Vec<Position>>>()
        })
        .collect()
}

/// One vertex out of its coordinate array. A declared Z or M that is missing
/// or null becomes zero and is counted: WKB has no way to leave an ordinate
/// out of one vertex of a geometry that has it.
fn position(
    value: &serde_json::Value,
    has_z: bool,
    has_m: bool,
    tally: &mut Tally,
) -> Option<Position> {
    let coordinates = value.as_array()?;
    let number = |index: usize| coordinates.get(index).and_then(serde_json::Value::as_f64);
    let ordinate = |index: usize, wanted: bool, tally: &mut Tally| {
        if !wanted {
            return None;
        }
        match number(index) {
            Some(value) => Some(value),
            None => {
                tally.nulled_ordinates += 1;
                Some(0.0)
            }
        }
    };
    let x = number(0)?;
    let y = number(1)?;
    let z = ordinate(2, has_z, tally);
    let m = ordinate(if has_z { 3 } else { 2 }, has_m, tally);
    Some(Position { x, y, z, m })
}

// ─── Attachments ────────────────────────────────────────────────────

/// What one attachment info the service lists says about itself.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAttachmentInfo {
    id: i64,
    /// The service's own id for it, which only a layer with global ids on has.
    /// A later delta pairs a change to this attachment on it, so it is written
    /// into the sidecar. Without one that attachment cannot be paired.
    #[serde(default)]
    global_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    keywords: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAttachmentGroup {
    parent_object_id: serde_json::Value,
    #[serde(default)]
    attachment_infos: Vec<RawAttachmentInfo>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGroups {
    #[serde(default)]
    attachment_groups: Vec<RawAttachmentGroup>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInfos {
    #[serde(default)]
    attachment_infos: Vec<RawAttachmentInfo>,
}

/// What became of one layer's attachments.
struct AttachmentsCarried {
    carried: usize,
    orphans: Vec<String>,
}

/// Everything one layer's attachment changes are worked out from, beside the
/// changes themselves.
struct AttachmentBasis<'a> {
    layer: &'a Layer,
    dataset: &'a str,
    /// Object id to the feature id ptolemy holds it under, off the index the
    /// feature pass wrote.
    features: &'a BTreeMap<String, String>,
    /// Global id to object id for the rows the feature pass fetched.
    global_ids: &'a BTreeMap<String, String>,
    previous: &'a Previous,
    directory: &'a Path,
    operator: &'a str,
}

/// What a delta did with one layer's attachments, on either path.
#[derive(Default)]
struct AttachmentDelta {
    added: usize,
    replaced: usize,
    deleted: usize,
    /// Paired and unmoved, so no bytes were fetched: an attachment the listing
    /// says is as it was loaded, or an add the service named that ptolemy
    /// already holds. Counted, which is the proof it was looked at.
    unchanged: usize,
    /// What it did not carry, each with the reason. An edit that pairs with
    /// nothing is one of these, not an error: the window is still worth
    /// loading.
    left: Vec<String>,
}

/// What ptolemy holds of one dataset's attachments, keyed by the global id the
/// service names each by.
///
/// The same shape the basis comes in, because it is what the next run pairs
/// against: a row here is what an operation leaves ptolemy holding.
type AttachmentIndex = BTreeMap<String, BasisAttachment>;

/// What ptolemy holds of one dataset's attachments, as this run pairs against it.
///
/// A delta wrote its own index, because its sidecar names only the attachments
/// it changed. A full extraction's sidecar names every one it carried, which is
/// the same statement made another way, so there is no index beside it to read.
fn basis_attachments(
    previous: &Previous,
    dataset: &str,
) -> Result<Vec<BasisAttachment>, ArcgisError> {
    if previous.sidecar.incremental {
        return Ok(
            changes::read_attachment_index(&previous.directory, dataset)?
                .into_iter()
                .map(|held| BasisAttachment {
                    global_id: Some(held.global_id),
                    feature_id: held.feature_id,
                    name: held.name,
                    oid: held.oid,
                    size: held.size,
                    content_type: held.content_type,
                })
                .collect(),
        );
    }
    Ok(previous
        .sidecar
        .attachments
        .iter()
        .filter(|op| op.dataset() == dataset)
        .filter_map(|op| match op {
            AttachmentOp::Add(held) | AttachmentOp::Update(held) => Some(BasisAttachment {
                global_id: held.global_id.clone(),
                feature_id: held.feature_id.clone(),
                name: held.name.clone(),
                oid: held.metadata.get("object_id").map(text),
                size: held
                    .metadata
                    .get("size")
                    .and_then(serde_json::Value::as_u64),
                content_type: held.content_type.clone(),
            }),
            AttachmentOp::Delete(_) => None,
        })
        .collect())
}

/// The index as the basis leaves it, before this window's operations are applied.
/// An attachment the previous extraction recorded no global id for is not in it:
/// the file is keyed by the id the service knows it by, and nothing else could
/// name it.
fn basis_index(basis: &[BasisAttachment]) -> AttachmentIndex {
    basis
        .iter()
        .filter_map(|record| Some((record.global_id.clone()?, record.clone())))
        .collect()
}

/// The index as a file holds it, in the order the map keeps it.
fn index_rows(index: &AttachmentIndex) -> Vec<changes::IndexedAttachment> {
    index
        .iter()
        .map(|(global_id, held)| changes::IndexedAttachment {
            global_id: global_id.clone(),
            feature_id: held.feature_id.clone(),
            name: held.name.clone(),
            oid: held.oid.clone(),
            size: held.size,
            content_type: held.content_type.clone(),
        })
        .collect()
}

/// What ptolemy holds of one attachment after an operation, written into the
/// index under the global id the service names it by now. A pairing that crossed
/// two global ids moves the row rather than leaving both, so the stale one cannot
/// outlive what it named.
fn reindex(index: &mut AttachmentIndex, stale: Option<&str>, held: BasisAttachment) {
    if held.global_id.as_deref() != stale
        && let Some(stale) = stale
    {
        index.remove(stale);
    }
    if let Some(global_id) = &held.global_id {
        index.insert(global_id.clone(), held);
    }
}

/// What to call an attachment the change file named: its file name, or the ids
/// it can be named by when it has none.
fn attachment_named(record: &AttachmentRecord) -> String {
    record.name.clone().unwrap_or_else(|| {
        record
            .global_id
            .clone()
            .or_else(|| record.attachment_id.map(|id| id.to_string()))
            .unwrap_or_else(|| "an unnamed attachment".to_string())
    })
}

/// What the change file said about an attachment beside its bytes, kept because
/// ptolemy's attachment has no field for any of it.
fn attachment_metadata(
    record: &AttachmentRecord,
    layer: &Layer,
    oid: Option<&String>,
) -> serde_json::Value {
    let mut metadata = serde_json::Map::new();
    metadata.insert("source_layer".into(), layer.name.clone().into());
    if let Some(id) = record.attachment_id {
        metadata.insert("attachment_id".into(), id.into());
    }
    if let Some(global_id) = &record.global_id {
        metadata.insert("global_id".into(), global_id.clone().into());
    }
    if let Some(parent) = &record.parent_global_id {
        metadata.insert("parent_global_id".into(), parent.clone().into());
    }
    if let Some(oid) = oid {
        metadata.insert("object_id".into(), oid.clone().into());
    }
    if let Some(size) = record.size {
        metadata.insert("size".into(), size.into());
    }
    serde_json::Value::Object(metadata)
}

/// The same for an attachment the service listed rather than named as an edit.
/// One function for the full extraction and the local diff, because the object
/// id and the size in here are what a later local diff pairs the attachment on:
/// two of these that disagreed would leave a diff unable to see its own basis.
fn listing_metadata(info: &RawAttachmentInfo, layer: &Layer, oid: &str) -> serde_json::Value {
    let mut metadata = serde_json::Map::new();
    metadata.insert("source_layer".into(), layer.name.clone().into());
    metadata.insert("attachment_id".into(), info.id.into());
    metadata.insert("object_id".into(), oid.to_string().into());
    if let Some(global_id) = &info.global_id {
        metadata.insert("global_id".into(), global_id.clone().into());
    }
    if let Some(size) = info.size {
        metadata.insert("size".into(), size.into());
    }
    if let Some(keywords) = &info.keywords {
        metadata.insert("keywords".into(), keywords.clone().into());
    }
    serde_json::Value::Object(metadata)
}

/// One attachment as a delta pairs against it: the service's own id where it had
/// one, the feature and the name ptolemy holds it under, and the object id, size
/// and content type it was last known by. The last three are what say whether an
/// attachment moved without its bytes being fetched to see.
#[derive(Clone)]
struct BasisAttachment {
    global_id: Option<String>,
    feature_id: String,
    name: String,
    oid: Option<String>,
    size: Option<u64>,
    content_type: Option<String>,
}

/// Where a delta's attachment bytes land: one file per blob under the dataset's
/// own directory, numbered so two blobs of one name cannot overwrite each other.
/// The directory is made on the first write, so a delta that carries no bytes
/// leaves no empty directory behind.
struct Blobs<'a> {
    directory: &'a Path,
    relative_dir: String,
    row: usize,
}

impl<'a> Blobs<'a> {
    fn new(directory: &'a Path, dataset: &str) -> Blobs<'a> {
        Blobs {
            directory,
            relative_dir: format!("{ATTACHMENTS_DIR}/{}", dataset_file_name(dataset)),
            row: 0,
        }
    }

    /// The file, named relative to the sidecar as the sidecar names it.
    fn write(&mut self, bytes: &[u8], name: &str) -> Result<String, ArcgisError> {
        let blob_dir = self.directory.join(&self.relative_dir);
        std::fs::create_dir_all(&blob_dir).map_err(|source| ArcgisError::Write {
            path: blob_dir.display().to_string(),
            source,
        })?;
        let blob = format!(
            "{}/{}-{}",
            self.relative_dir,
            self.row,
            safe_file_name(name)
        );
        self.row += 1;
        std::fs::write(self.directory.join(&blob), bytes).map_err(|source| ArcgisError::Write {
            path: blob.clone(),
            source,
        })?;
        Ok(blob)
    }
}

/// Everything on one object id under one name, as the fallback pairing groups
/// it: the attachments the service lists there now, and the ones the previous
/// extraction carried off it, both as positions in their own lists.
type NameGroup = (Vec<usize>, Vec<usize>);

/// The basis record a server-reported add is already loaded as, struck off as
/// matched so two adds cannot pair with one record.
///
/// By global id, and otherwise by the feature and the name, which is the pairing
/// a service keeping no attachment global ids leaves. Two records of one name on
/// one feature pair with nothing, for the reason a local diff gives: the name is
/// the only handle, and the loader has no better one.
fn already_loaded(
    basis: &[BasisAttachment],
    used: &mut [bool],
    record: &AttachmentRecord,
    oid: Option<&str>,
) -> Result<Option<usize>, String> {
    if let Some(global_id) = record.global_id.as_deref() {
        for (at, held) in basis.iter().enumerate() {
            if !used[at] && held.global_id.as_deref() == Some(global_id) {
                used[at] = true;
                return Ok(Some(at));
            }
        }
    }
    let (Some(oid), Some(name)) = (oid, record.name.as_deref()) else {
        return Ok(None);
    };
    let same: Vec<usize> = basis
        .iter()
        .enumerate()
        .filter(|(at, held)| !used[*at] && held.oid.as_deref() == Some(oid) && held.name == name)
        .map(|(at, _)| at)
        .collect();
    match same.as_slice() {
        [] => Ok(None),
        [at] => {
            used[*at] = true;
            Ok(Some(*at))
        }
        many => Err(format!(
            "the service says {name} was added to object id {oid}, which already holds {} attachments of that name, and a name on a feature is the only handle either side has, so which of them this is cannot be told and nothing was written",
            many.len()
        )),
    }
}

/// Whether what the service says about an attachment now differs from what it
/// was loaded as, and whether the two can be compared at all: an attachment
/// nothing wrote a size or a content type down for cannot be told apart from a
/// new one without fetching the bytes.
fn moved_from(
    size: Option<u64>,
    content_type: Option<&str>,
    loaded: &BasisAttachment,
) -> (bool, bool) {
    let comparable = (size.is_some() && loaded.size.is_some())
        || (content_type.is_some() && loaded.content_type.is_some());
    let moved = size.is_some_and(|size| Some(size) != loaded.size)
        || content_type.is_some_and(|kind| Some(kind) != loaded.content_type.as_deref());
    (comparable, moved)
}

impl ArcgisSource {
    /// One layer's attachments: listed, downloaded, written as files and named
    /// in the sidecar. A blob that cannot be attributed to a feature the
    /// extraction wrote is skipped and said to be skipped.
    fn attachments(
        &self,
        layer: &Layer,
        dataset: &str,
        minted: &BTreeMap<String, String>,
        directory: &Path,
        operator: &str,
        out: &mut Vec<AttachmentOp>,
    ) -> Result<AttachmentsCarried, ArcgisError> {
        let mut carried = AttachmentsCarried {
            carried: 0,
            orphans: Vec::new(),
        };
        let relative_dir = format!("{ATTACHMENTS_DIR}/{}", dataset_file_name(dataset));
        let blob_dir = directory.join(&relative_dir);
        std::fs::create_dir_all(&blob_dir).map_err(|source| ArcgisError::Write {
            path: blob_dir.display().to_string(),
            source,
        })?;

        let listed = self.list_attachments(layer, minted)?;
        for (row, (oid, info)) in listed.iter().enumerate() {
            let Some(feature_id) = minted.get(oid) else {
                carried.orphans.push(format!(
                    "attachment {} belongs to object id {oid}, which is not a feature this extraction wrote, so there is nothing to attach it to",
                    info.id
                ));
                continue;
            };
            let bytes = match self.attachment_blob(layer, oid, info) {
                Ok(bytes) => bytes,
                Err(error) => {
                    carried.orphans.push(format!(
                        "the service would not hand over attachment {} ({error}), so it was left where it is",
                        info.id
                    ));
                    continue;
                }
            };
            let name = info
                .name
                .clone()
                .unwrap_or_else(|| format!("{}-{row}", layer.name));
            let blob = format!("{relative_dir}/{row}-{}", safe_file_name(&name));
            std::fs::write(directory.join(&blob), &bytes).map_err(|source| ArcgisError::Write {
                path: blob.clone(),
                source,
            })?;
            out.push(AttachmentOp::Add(NewAttachment {
                dataset: dataset.to_string(),
                feature_id: feature_id.clone(),
                name,
                content_type: info.content_type.clone(),
                file: blob,
                metadata: listing_metadata(info, layer, oid),
                created_by: operator.to_string(),
                global_id: info.global_id.clone(),
            }));
            carried.carried += 1;
        }
        Ok(carried)
    }

    /// One layer's attachment changes, carried.
    ///
    /// An add or a replacement is bytes: they come off the URL the change file
    /// named, through the same client every other request goes through. A
    /// replacement or a delete is a pairing: what ptolemy holds is written down
    /// by global id, and the basis is the previous extraction's own record of
    /// it, so an edit finds the feature and the name it was loaded under. An
    /// edit that pairs with nothing is counted and named rather than guessed
    /// onto a feature, and rather than failing the extraction.
    ///
    /// An add is paired against the basis as well, and not applied for being an
    /// add. A window that ends where the next one begins reports the edits on
    /// that boundary twice, which a generation scheme counting whole windows does
    /// on every run and a live service does at the edges, so an add of an
    /// attachment ptolemy already holds byte for byte is counted and dropped, and
    /// one whose size or content type has moved since becomes a replacement. The
    /// alternative is a second copy of one name on one feature, which is the one
    /// state the loader cannot act on afterwards.
    ///
    /// The index this leaves behind is the basis with these operations applied,
    /// which is what the next delta of a chain pairs against. It is written
    /// even where nothing changed and even where nothing could be paired: what
    /// ptolemy holds does not stop being true because this window was quiet.
    fn attachment_delta(
        &self,
        held: &AttachmentBasis<'_>,
        edits: &AttachmentEdits,
        out: &mut Vec<AttachmentOp>,
    ) -> Result<AttachmentDelta, ArcgisError> {
        let (layer, dataset) = (held.layer, held.dataset);
        let mut delta = AttachmentDelta::default();
        // what ptolemy holds and what the service last said about each, which
        // together are the only handle the loader has on one and the only way to
        // tell an edit already applied from a real one
        let basis = basis_attachments(held.previous, dataset)?;
        let mut index = basis_index(&basis);
        let Some(global_id_field) = &layer.global_id_field else {
            delta.left.push(format!(
                "a change file names every attachment edit by global id and {} declares no global id field, so the {} edit{} it named could not be paired with anything and none were carried",
                layer.name,
                edits.adds.len() + edits.updates.len() + edits.deleted.len(),
                plural(edits.adds.len() + edits.updates.len() + edits.deleted.len())
            ));
            changes::write_attachment_index(held.directory, dataset, &index_rows(&index))?;
            return Ok(delta);
        };

        // the parent of an added attachment is a feature that need not have
        // changed itself, so one this pass did not fetch is asked for by name
        let mut parents = held.global_ids.clone();
        let wanted: Vec<String> = edits
            .adds
            .iter()
            .filter_map(|record| record.parent_global_id.clone())
            .filter(|guid| !parents.contains_key(guid))
            .collect::<BTreeSet<String>>()
            .into_iter()
            .collect();
        if !wanted.is_empty() {
            parents.extend(self.oids_by_global_id(layer, global_id_field, &wanted)?);
        }

        let mut blobs = Blobs::new(held.directory, dataset);

        let mut used = vec![false; basis.len()];
        for record in &edits.adds {
            let named = attachment_named(record);
            let Some(parent) = &record.parent_global_id else {
                delta.left.push(format!(
                    "the service says {named} was added and names no feature it hangs off, so there is nothing to attach it to"
                ));
                continue;
            };
            let oid = parents.get(parent);
            let Some(feature_id) = oid.and_then(|oid| held.features.get(oid)) else {
                delta.left.push(format!(
                    "the service says {named} was added to the feature {parent}, which is not a feature this extraction or an earlier one wrote, so there is nothing to attach it to"
                ));
                continue;
            };
            // an add is not taken on trust: a window that ends where another
            // began reports the same edit twice, so what the basis holds decides
            // whether this is a first copy, new bytes for one already loaded, or
            // nothing at all
            let loaded = match already_loaded(&basis, &mut used, record, oid.map(String::as_str)) {
                Ok(loaded) => loaded.map(|at| basis[at].clone()),
                Err(reason) => {
                    delta.left.push(reason);
                    continue;
                }
            };
            if let Some(loaded) = &loaded {
                let (comparable, moved) =
                    moved_from(record.size, record.content_type.as_deref(), loaded);
                if comparable && !moved {
                    // already in ptolemy, byte for byte as far as anything says,
                    // so nothing is fetched and nothing is written
                    delta.unchanged += 1;
                    reindex(
                        &mut index,
                        loaded.global_id.as_deref(),
                        BasisAttachment {
                            global_id: record
                                .global_id
                                .clone()
                                .or_else(|| loaded.global_id.clone()),
                            oid: oid.cloned().or_else(|| loaded.oid.clone()),
                            ..loaded.clone()
                        },
                    );
                    continue;
                }
                if !comparable {
                    delta.left.push(format!(
                        "the service says {named} was added and ptolemy already holds it, and nothing written down says what size it was loaded at, so the bytes were fetched and carried as a replacement rather than taken to be the same"
                    ));
                }
            }
            let bytes = match self.attachment_bytes(record) {
                Ok(bytes) => bytes,
                Err(reason) => {
                    delta.left.push(format!("{named} was added and {reason}"));
                    continue;
                }
            };
            // the copy ptolemy holds is found by the name it went up under, so a
            // replacement keeps that name and a rename since is not carried
            let name = match &loaded {
                Some(loaded) => loaded.name.clone(),
                None => named.clone(),
            };
            if name != named {
                delta.left.push(format!(
                    "the service now calls the attachment it says was added {named} and ptolemy holds it as {name}, which is what pairs the two, so the new bytes went up under the old name"
                ));
            }
            let file = blobs.write(&bytes, &name)?;
            let landed = NewAttachment {
                dataset: dataset.to_string(),
                feature_id: match &loaded {
                    Some(loaded) => loaded.feature_id.clone(),
                    None => feature_id.clone(),
                },
                name: name.clone(),
                content_type: record.content_type.clone(),
                file,
                metadata: attachment_metadata(record, layer, oid),
                created_by: held.operator.to_string(),
                global_id: record.global_id.clone(),
            };
            reindex(
                &mut index,
                loaded
                    .as_ref()
                    .and_then(|loaded| loaded.global_id.as_deref()),
                BasisAttachment {
                    global_id: record
                        .global_id
                        .clone()
                        .or_else(|| loaded.as_ref().and_then(|loaded| loaded.global_id.clone())),
                    feature_id: landed.feature_id.clone(),
                    name,
                    oid: oid.cloned(),
                    size: record.size,
                    content_type: record.content_type.clone(),
                },
            );
            // ptolemy has no route that changes an attachment, so new bytes for
            // one already loaded ride as the operation the loader turns into a
            // delete and an upload
            match loaded {
                None => {
                    out.push(AttachmentOp::Add(landed));
                    delta.added += 1;
                }
                Some(_) => {
                    out.push(AttachmentOp::Update(landed));
                    delta.replaced += 1;
                }
            }
        }

        for record in &edits.updates {
            let named = attachment_named(record);
            let Some(global_id) = &record.global_id else {
                delta.left.push(format!(
                    "the service says {named} was changed and names no global id for it, so which loaded attachment it is cannot be told"
                ));
                continue;
            };
            let Some(loaded) = index.get(global_id).cloned() else {
                delta.left.push(format!(
                    "the service says the attachment {global_id} was changed, and nothing written down says which feature it was loaded onto, so the new bytes were not carried"
                ));
                continue;
            };
            let bytes = match self.attachment_bytes(record) {
                Ok(bytes) => bytes,
                Err(reason) => {
                    delta.left.push(format!("{named} was changed and {reason}"));
                    continue;
                }
            };
            // the name it was loaded under is what finds the copy to replace,
            // so a rename in the same edit is not carried
            if record
                .name
                .as_deref()
                .is_some_and(|fresh| fresh != loaded.name)
            {
                delta.left.push(format!(
                    "the service now calls the attachment {global_id} {named} and ptolemy holds it as {}, which is what pairs the two, so the new bytes went up under the old name",
                    loaded.name
                ));
            }
            let file = blobs.write(&bytes, &loaded.name)?;
            out.push(AttachmentOp::Update(NewAttachment {
                dataset: dataset.to_string(),
                feature_id: loaded.feature_id.clone(),
                name: loaded.name.clone(),
                content_type: record.content_type.clone(),
                file,
                metadata: attachment_metadata(record, layer, None),
                created_by: held.operator.to_string(),
                global_id: Some(global_id.clone()),
            }));
            // the new size is what the next window's adds are held against, so
            // the index carries it rather than what was loaded first
            reindex(
                &mut index,
                Some(global_id),
                BasisAttachment {
                    size: record.size.or(loaded.size),
                    content_type: record.content_type.clone().or(loaded.content_type.clone()),
                    ..loaded
                },
            );
            delta.replaced += 1;
        }

        for global_id in &edits.deleted {
            let Some(loaded) = index.remove(global_id) else {
                delta.left.push(format!(
                    "the service says the attachment {global_id} is gone, and nothing written down says which feature it was loaded onto, so nothing was written to delete it"
                ));
                continue;
            };
            out.push(AttachmentOp::Delete(DeleteAttachment {
                dataset: dataset.to_string(),
                feature_id: loaded.feature_id,
                name: loaded.name,
                global_id: Some(global_id.clone()),
            }));
            delta.deleted += 1;
        }

        changes::write_attachment_index(held.directory, dataset, &index_rows(&index))?;
        Ok(delta)
    }

    /// One layer's attachments diffed, for a delta the service named nothing
    /// about.
    ///
    /// The current attachments are listed the way a full extraction lists them
    /// and paired with what the previous extraction wrote down: by global id
    /// where both sides have one, and otherwise by the object id the attachment
    /// hangs off and the name it is under, which is the only other handle either
    /// side has. That fallback is what lets a service keeping no attachment
    /// global ids be diffed rather than skipped.
    ///
    /// The size is deliberately not part of that key. A changed size has to read
    /// as a replacement, and reading it as a delete and an add instead would have
    /// the loader upload a second attachment of one name onto the feature and
    /// then refuse to pick which of the two the delete meant.
    ///
    /// A pair whose size or content type moved is a replacement and its bytes are
    /// fetched. A pair that agrees is counted and nothing is fetched for it. A
    /// listing that paired with nothing is an add, and a record that paired with
    /// nothing is a delete, which is also what an attachment on a feature this
    /// delta deleted comes to: ptolemy's delete is a new version of the feature
    /// rather than a row removed, and it leaves the attachments hanging off it
    /// where they are, so nothing but this delete would take the blob out.
    ///
    /// Two attachments of one name on one feature is a pairing neither this nor
    /// the loader can pick between, so the group is counted and named and nothing
    /// is written for it.
    fn attachment_diff(
        &self,
        held: &AttachmentBasis<'_>,
        out: &mut Vec<AttachmentOp>,
    ) -> Result<AttachmentDelta, ArcgisError> {
        let (layer, dataset) = (held.layer, held.dataset);
        let mut diff = AttachmentDelta::default();
        let basis = basis_attachments(held.previous, dataset)?;
        let listed = self.list_attachments(layer, held.features)?;
        // what ptolemy holds, by the global id the service knows it by, which is
        // what a run that can ride extractChanges pairs its edits against
        let mut index = basis_index(&basis);

        // paired as `(listing, record)`, and both sides are struck off as they
        // are matched, so what is left over is exactly what appeared or vanished
        let mut paired: Vec<(usize, usize)> = Vec::new();
        let mut matched = vec![false; listed.len()];
        let mut used = vec![false; basis.len()];

        let by_global: BTreeMap<&str, usize> = basis
            .iter()
            .enumerate()
            .filter_map(|(at, record)| Some((record.global_id.as_deref()?, at)))
            .collect();
        for (at, (_, info)) in listed.iter().enumerate() {
            if let Some(global_id) = info.global_id.as_deref()
                && let Some(&record) = by_global.get(global_id)
                && !used[record]
            {
                matched[at] = true;
                used[record] = true;
                paired.push((at, record));
            }
        }

        // the object id and the name, for what has no global id on one side or
        // the other
        let mut groups: BTreeMap<(&str, &str), NameGroup> = BTreeMap::new();
        for (at, (oid, info)) in listed.iter().enumerate() {
            if matched[at] {
                continue;
            }
            match info.name.as_deref() {
                Some(name) => groups.entry((oid.as_str(), name)).or_default().0.push(at),
                None => {
                    matched[at] = true;
                    diff.left.push(format!(
                        "the service lists attachment {} on object id {oid} under no name and under no global id the previous extraction holds, so whether it is one already loaded cannot be told and it was left where it is",
                        info.id
                    ));
                }
            }
        }
        for (at, record) in basis.iter().enumerate() {
            if used[at] {
                continue;
            }
            match record.oid.as_deref() {
                Some(oid) => groups
                    .entry((oid, record.name.as_str()))
                    .or_default()
                    .1
                    .push(at),
                None => {
                    used[at] = true;
                    diff.left.push(format!(
                        "the previous extraction recorded no object id for {} and the service lists no attachment under its global id now, so nothing could be paired with it and it was left in ptolemy",
                        record.name
                    ));
                }
            }
        }
        for ((oid, name), (current, held_now)) in groups {
            match (current.as_slice(), held_now.as_slice()) {
                ([listing], [record]) => {
                    matched[*listing] = true;
                    used[*record] = true;
                    paired.push((*listing, *record));
                }
                // one side only: an add or a delete, which the walks below make
                ([], _) | (_, []) => {}
                (current, held_now) => {
                    diff.left.push(format!(
                        "object id {oid} carries {} attachments called {name} and the previous extraction holds {} of that name on it, and a name on a feature is the only handle either side has, so none of them were paired and nothing was written for any of them",
                        current.len(),
                        held_now.len()
                    ));
                    for at in current {
                        matched[*at] = true;
                    }
                    for at in held_now {
                        used[*at] = true;
                    }
                }
            }
        }

        let mut blobs = Blobs::new(held.directory, dataset);
        for (listing, record) in paired {
            let (oid, info) = &listed[listing];
            let record = &basis[record];
            // ptolemy holds it on the feature and under the name it was loaded
            // as, and the index says so by whatever global id the service names
            // it by now, with what the listing says the bytes are
            reindex(
                &mut index,
                record.global_id.as_deref(),
                BasisAttachment {
                    global_id: info.global_id.clone().or_else(|| record.global_id.clone()),
                    feature_id: record.feature_id.clone(),
                    name: record.name.clone(),
                    oid: Some(oid.clone()),
                    size: info.size.or(record.size),
                    content_type: info.content_type.clone().or(record.content_type.clone()),
                },
            );
            // only what the listing states can have moved: one that states
            // neither size nor content type says nothing about the bytes, and
            // fetching them again on that would be a guess paid for in traffic
            let (_, moved) = moved_from(info.size, info.content_type.as_deref(), record);
            if !moved {
                diff.unchanged += 1;
                continue;
            }
            let bytes = match self.attachment_blob(layer, oid, info) {
                Ok(bytes) => bytes,
                Err(error) => {
                    diff.left.push(format!(
                        "{} on object id {oid} is not what was loaded and the service would not hand over the new bytes ({error}), so the copy in ptolemy stands",
                        record.name
                    ));
                    continue;
                }
            };
            // the name it was loaded under is what finds the copy to replace, so
            // a rename since is not carried
            if info
                .name
                .as_deref()
                .is_some_and(|fresh| fresh != record.name)
            {
                diff.left.push(format!(
                    "the service now calls attachment {} on object id {oid} {}, and ptolemy holds it as {}, which is what pairs the two, so the new bytes went up under the old name",
                    info.id,
                    info.name.as_deref().unwrap_or_default(),
                    record.name
                ));
            }
            let file = blobs.write(&bytes, &record.name)?;
            out.push(AttachmentOp::Update(NewAttachment {
                dataset: dataset.to_string(),
                feature_id: record.feature_id.clone(),
                name: record.name.clone(),
                content_type: info.content_type.clone(),
                file,
                metadata: listing_metadata(info, layer, oid),
                created_by: held.operator.to_string(),
                global_id: info.global_id.clone().or_else(|| record.global_id.clone()),
            }));
            diff.replaced += 1;
        }

        for (at, (oid, info)) in listed.iter().enumerate() {
            if matched[at] {
                continue;
            }
            let Some(name) = info.name.clone() else {
                // counted above, where the pairing gave up on it
                continue;
            };
            let Some(feature_id) = held.features.get(oid) else {
                diff.left.push(format!(
                    "the service lists {name} on object id {oid}, which is not a row this delta or the previous extraction holds a feature for, so there is nothing to attach it to"
                ));
                continue;
            };
            let bytes = match self.attachment_blob(layer, oid, info) {
                Ok(bytes) => bytes,
                Err(error) => {
                    diff.left.push(format!(
                        "{name} on object id {oid} is new and the service would not hand it over ({error}), so it was left where it is"
                    ));
                    continue;
                }
            };
            let file = blobs.write(&bytes, &name)?;
            out.push(AttachmentOp::Add(NewAttachment {
                dataset: dataset.to_string(),
                feature_id: feature_id.clone(),
                name: name.clone(),
                content_type: info.content_type.clone(),
                file,
                metadata: listing_metadata(info, layer, oid),
                created_by: held.operator.to_string(),
                global_id: info.global_id.clone(),
            }));
            reindex(
                &mut index,
                None,
                BasisAttachment {
                    global_id: info.global_id.clone(),
                    feature_id: feature_id.clone(),
                    name,
                    oid: Some(oid.clone()),
                    size: info.size,
                    content_type: info.content_type.clone(),
                },
            );
            diff.added += 1;
        }

        for (at, record) in basis.iter().enumerate() {
            if used[at] {
                continue;
            }
            out.push(AttachmentOp::Delete(DeleteAttachment {
                dataset: dataset.to_string(),
                feature_id: record.feature_id.clone(),
                name: record.name.clone(),
                global_id: record.global_id.clone(),
            }));
            if let Some(global_id) = &record.global_id {
                index.remove(global_id);
            }
            diff.deleted += 1;
        }

        changes::write_attachment_index(held.directory, dataset, &index_rows(&index))?;
        Ok(diff)
    }

    /// One listed attachment's bytes, off the route the service holds it at.
    fn attachment_blob(
        &self,
        layer: &Layer,
        oid: &str,
        info: &RawAttachmentInfo,
    ) -> Result<Vec<u8>, ArcgisError> {
        let route = format!(
            "{}/{}/{oid}/attachments/{}",
            self.service.url, layer.id, info.id
        );
        attachment_file(self.fetch.as_ref(), &route, info.size)
    }

    /// The object ids of the features these global ids name, asked of the
    /// service through the `where` support every real Esri server has. Batched
    /// by the same count an attachment listing is, because what bounds it is
    /// the length of the clause.
    fn oids_by_global_id(
        &self,
        layer: &Layer,
        global_id_field: &str,
        guids: &[String],
    ) -> Result<BTreeMap<String, String>, ArcgisError> {
        let Some(oid_field) = layer.object_id_field.as_deref() else {
            return Ok(BTreeMap::new());
        };
        let route = format!("{}/{}/query", self.service.url, layer.id);
        let mut out = BTreeMap::new();
        for batch in guids.chunks(ATTACHMENT_BATCH) {
            let listed = batch
                .iter()
                .map(|guid| format!("'{}'", guid.replace('\'', "''")))
                .collect::<Vec<String>>()
                .join(",");
            let mut params = vec![
                ("where", format!("{global_id_field} IN ({listed})")),
                ("outFields", format!("{global_id_field},{oid_field}")),
                ("returnGeometry", "false".to_string()),
            ];
            if let Some(version) = &self.service.gdb_version {
                params.push(("gdbVersion", version.clone()));
            }
            let value = json_post(self.fetch.as_ref(), &route, &params)?;
            let page: RawPage =
                serde_json::from_value(value).map_err(|error| ArcgisError::BadShape {
                    route: route.clone(),
                    message: error.to_string(),
                })?;
            for feature in &page.features {
                let (Some(guid), Some(oid)) = (
                    feature.attributes.get(global_id_field),
                    feature.attributes.get(oid_field),
                ) else {
                    continue;
                };
                out.insert(text(guid), text(oid));
            }
        }
        Ok(out)
    }

    /// One changed attachment's bytes. The URL is absolute and on the service's
    /// own host, so the token rides on it the way it rides on every other
    /// request. The error is a reason for the report rather than a failure,
    /// because one blob the service will not hand over is not the run.
    fn attachment_bytes(&self, record: &AttachmentRecord) -> Result<Vec<u8>, String> {
        let url = record
            .url
            .as_deref()
            .ok_or("the change file names no URL to fetch it from")?;
        attachment_file(self.fetch.as_ref(), url, record.size)
            .map_err(|error| format!("the service would not hand it over ({error})"))
    }

    /// Every attachment of the features named in `features`, as `(object id,
    /// info)`, asked about by the object ids that map's keys are. Through
    /// `queryAttachments` in batches where the layer supports it, and one listing
    /// per feature where it does not.
    fn list_attachments(
        &self,
        layer: &Layer,
        features: &BTreeMap<String, String>,
    ) -> Result<Vec<(String, RawAttachmentInfo)>, ArcgisError> {
        let mut listed = Vec::new();
        let oids: Vec<&String> = features.keys().collect();
        if layer.supports_query_attachments {
            let route = format!("{}/{}/queryAttachments", self.service.url, layer.id);
            for batch in oids.chunks(ATTACHMENT_BATCH) {
                let ids = batch
                    .iter()
                    .map(|oid| oid.as_str())
                    .collect::<Vec<&str>>()
                    .join(",");
                let mut params = vec![("objectIds", ids)];
                if let Some(version) = &self.service.gdb_version {
                    params.push(("gdbVersion", version.clone()));
                }
                let value = json(self.fetch.as_ref(), &route, &params)?;
                let groups: RawGroups =
                    serde_json::from_value(value).map_err(|error| ArcgisError::BadShape {
                        route: route.clone(),
                        message: error.to_string(),
                    })?;
                for group in groups.attachment_groups {
                    let oid = text(&group.parent_object_id);
                    for info in group.attachment_infos {
                        listed.push((oid.clone(), info));
                    }
                }
            }
            return Ok(listed);
        }
        for oid in oids {
            let route = format!("{}/{}/{oid}/attachments", self.service.url, layer.id);
            let mut params: Vec<(&str, String)> = Vec::new();
            if let Some(version) = &self.service.gdb_version {
                params.push(("gdbVersion", version.clone()));
            }
            let value = json(self.fetch.as_ref(), &route, &params)?;
            let infos: RawInfos =
                serde_json::from_value(value).map_err(|error| ArcgisError::BadShape {
                    route: route.clone(),
                    message: error.to_string(),
                })?;
            for info in infos.attachment_infos {
                listed.push((oid.clone(), info));
            }
        }
        Ok(listed)
    }
}

/// The log's account of one layer's attachments, decided by what was carried.
fn place_attachments(
    layer: &Layer,
    carried: AttachmentsCarried,
    placed: &mut Vec<(Item, Placed)>,
    conversions: &mut Vec<Conversion>,
) {
    let item = verdict::attachment_item(layer);
    if carried.carried > 0 {
        let destination = format!("attachments of {}", layer.name);
        placed.push((item, Placed::At(destination.clone())));
        if !carried.orphans.is_empty() {
            conversions.push(Conversion {
                location: layer.name.clone(),
                kind: ItemKind::EmbeddedResource,
                detail: format!(
                    "{} attachment{} carried",
                    carried.carried,
                    plural(carried.carried)
                ),
                destination: Some(destination),
                losses: carried.orphans,
            });
        }
    } else {
        placed.push((
            item,
            Placed::Left(if carried.orphans.is_empty() {
                format!(
                    "{} holds no attachments on the features that were written",
                    layer.name
                )
            } else {
                carried.orphans.join("; ")
            }),
        ));
    }
}

/// How the delta learned what happened to the attachments, which is the one
/// thing the two paths' report rows word differently: one was told, the other
/// looked.
enum AttachmentSource {
    /// The service named the edits, and every one of them was held against what
    /// ptolemy already has.
    Named,
    /// verne listed them and paired them itself.
    Listed,
}

/// The log's account of one layer's attachments after a delta, on either path.
/// The counts are what was carried, the unchanged ones are the proof the rest
/// were looked at rather than assumed, and the reasons are what could not be
/// placed.
fn place_attachment_delta(
    layer: &Layer,
    delta: AttachmentDelta,
    source: AttachmentSource,
    placed: &mut Vec<(Item, Placed)>,
    conversions: &mut Vec<Conversion>,
) {
    let item = verdict::attachment_item(layer);
    if delta.added + delta.replaced + delta.deleted == 0 {
        placed.push((
            item,
            Placed::Left(match (&source, delta.left.is_empty(), delta.unchanged) {
                (_, false, _) => delta.left.join("; "),
                (AttachmentSource::Named, true, 0) => format!(
                    "the service names no attachment edit on {} in this window, so the attachments already loaded stand",
                    layer.name
                ),
                (AttachmentSource::Named, true, held) => format!(
                    "every attachment edit the service names on {} in this window, {held} of them, is already loaded, so nothing was written",
                    layer.name
                ),
                (AttachmentSource::Listed, true, 0) => format!(
                    "{} holds no attachments on the rows this delta covers, and the previous extraction carried none off it either",
                    layer.name
                ),
                (AttachmentSource::Listed, true, held) => format!(
                    "the attachments of {} were listed again and paired with the previous extraction's: {held} unchanged, none added, replaced or deleted, so the ones already loaded stand",
                    layer.name
                ),
            }),
        ));
        return;
    }
    let destination = format!("attachments of {}", layer.name);
    placed.push((item, Placed::At(destination.clone())));
    conversions.push(Conversion {
        location: layer.name.clone(),
        kind: ItemKind::EmbeddedResource,
        detail: format!(
            "{} attachment{} added, {} replaced, {} deleted; {} unchanged",
            delta.added,
            plural(delta.added),
            delta.replaced,
            delta.deleted,
            delta.unchanged
        ),
        destination: Some(destination),
        losses: delta.left,
    });
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}
