//! Extracting a geodatabase into a form ptolemy accepts.
//!
//! The source is still read-only: [`GdbSource::extract`] takes `&self` like
//! everything else on it, reads through the same open dataset the inventory
//! does, and writes only into the directory it is handed.
//!
//! Nothing here decides whether a thing can be carried. That was decided in
//! `verdict.rs`, and the log restates the verdict rather than forming a second
//! opinion, so a report and the extraction beside it cannot disagree about the
//! same row.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use geoplumb::elements::{
    Cardinality, RelatedTableType, Relationship, RelationshipType, WrittenTable,
    write_filegdb_geopackage,
};
use verne_core::{
    AttachmentOp, DatasetPlan, ExtractionLog, GEOPACKAGE_FILE, Item, ItemKind, NewDataset,
    NewDomain, NewField, NewRelationship, NewSchema, NewSubtype, SIDECAR_FILE, Sidecar, Source,
    check_rows,
};

use crate::features::{self, OriginalRef};
use crate::scan::{self, Scan, Table};
use crate::source::{GdbError, GdbSource};
use crate::verdict;

/// Where an extraction landed.
#[derive(Debug, Clone)]
pub struct Extraction {
    pub directory: PathBuf,
    pub sidecar_path: PathBuf,
    /// The GeoPackage the features went to, absent when none was written.
    pub geopackage_path: Option<PathBuf>,
    pub sidecar: Sidecar,
}

impl GdbSource {
    /// Read the geodatabase and write it out into `directory`.
    ///
    /// `&self` throughout: the geodatabase is open read-only and nothing here
    /// touches it. The `operator` is recorded in the log, which is what makes
    /// an extraction accountable rather than anonymous.
    pub fn extract(&self, directory: &Path, operator: &str) -> Result<Extraction, GdbError> {
        let scan = scan::scan(&self.geodatabase)?;
        let items = verdict::items(&scan);
        if items.is_empty() {
            return Err(GdbError::NothingFound);
        }
        std::fs::create_dir_all(directory).map_err(|source| GdbError::Write {
            path: directory.display().to_string(),
            source,
        })?;

        let mut placed: Vec<(Item, Placed)> = Vec::new();
        let mut conversions: Vec<Conversion> = Vec::new();

        let mut datasets = dataset_plans(&scan, operator, &mut placed, &mut conversions);
        let relationships = relationship_classes(&scan, &datasets, &mut placed);
        let mut topology_rules = Vec::new();
        for judged in verdict::topology_rules(&scan) {
            if let Some(rule) = judged.carried {
                placed.push((
                    judged.item,
                    Placed::At(format!("topology rules of {}", rule.dataset)),
                ));
                topology_rules.push(rule);
            }
        }
        for scanned in &scan.topologies {
            let topology = &scanned.topology;
            let carried = topology_rules
                .iter()
                .any(|rule| rule.topology == topology.name);
            placed.push((
                verdict::topology_item(topology),
                match carried {
                    true => Placed::At(format!("topology rules of {}", topology.name)),
                    false => Placed::Left(
                        "none of the topology's rules could be carried, so there is nothing of it to create".into(),
                    ),
                },
            ));
        }

        let geopackage_path = directory.join(GEOPACKAGE_FILE);
        let tables: Vec<&str> = datasets
            .iter()
            .map(|plan| plan.source_table.as_str())
            .collect();
        let written_tables = write_filegdb_geopackage(&self.geodatabase, &tables, &geopackage_path)
            .map_err(|source| GdbError::Convert {
                path: geopackage_path.display().to_string(),
                source,
            })?;
        for written in &written_tables {
            let Some(plan) = datasets
                .iter_mut()
                .find(|plan| plan.source_table == written.name)
            else {
                continue;
            };
            plan.layer = Some(written.name.clone());
            conversions.push(geopackage_conversion(&scan, written));
        }

        // the features again, in the form the loader posts: it reads no
        // GeoPackage, so it cannot open the one holding the same rows
        let owned: Vec<(String, String)> = datasets
            .iter()
            .map(|plan| (plan.source_table.clone(), plan.dataset.name.clone()))
            .collect();
        let named: Vec<(&str, &str)> = owned
            .iter()
            .map(|(table, dataset)| (table.as_str(), dataset.as_str()))
            .collect();
        let written = features::write(&self.geodatabase, &scan, directory, &named, operator)?;
        // every blob a geodatabase carries is an add: this path has no delta
        let attachments: Vec<AttachmentOp> = written
            .attachments
            .into_iter()
            .map(AttachmentOp::Add)
            .collect();
        for file in &written.files {
            let Some(plan) = datasets
                .iter_mut()
                .find(|plan| plan.source_table == file.source_table)
            else {
                continue;
            };
            plan.features = file.path.clone();
            conversions.push(Conversion {
                location: file.source_table.clone(),
                kind: ItemKind::FeatureCollection,
                detail: format!("{} feature{}", file.features, plural(file.features)),
                destination: file.path.clone(),
                losses: file.losses.clone(),
            });
        }
        place_attachments(
            &scan,
            &named,
            &written.attachment_files,
            &mut placed,
            &mut conversions,
        );
        let object_ids: BTreeMap<&str, &[u64]> = written
            .files
            .iter()
            .map(|file| (file.source_table.as_str(), file.object_ids.as_slice()))
            .collect();
        let check = check_rows(directory, &datasets, &|dataset, line, _| {
            i64::try_from(object_ids[dataset][line]).ok()
        })?;

        let mut log = ExtractionLog::new(operator);
        // walked in report order, so the log reads down the same list the
        // markdown report does
        for item in &items {
            match placed.iter().find(|(held, _)| held == item) {
                Some((_, Placed::At(destination))) => log.carried(item, destination),
                Some((_, Placed::Left(reason))) => log.skipped(item, reason),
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

        let sidecar = Sidecar {
            source: self.describe(),
            incremental: false,
            ptolemy_dataset_ids: BTreeMap::new(),
            geopackage: Some(GEOPACKAGE_FILE.to_string()),
            datasets,
            relationships,
            attachments,
            log,
            topology_rules,
            breaking_rows: check.breaking_rows,
        };
        let sidecar_path = directory.join(SIDECAR_FILE);
        std::fs::write(&sidecar_path, sidecar.to_json() + "\n").map_err(|source| {
            GdbError::Write {
                path: sidecar_path.display().to_string(),
                source,
            }
        })?;

        Ok(Extraction {
            directory: directory.to_path_buf(),
            sidecar_path,
            geopackage_path: Some(geopackage_path),
            sidecar,
        })
    }
}

/// What the GeoPackage step did to one table, beside what the report already
/// says about it. A GeoPackage is a good deal closer to a geodatabase than
/// ptolemy is, so most of this is empty and the losses that stay are the ones
/// worth naming.
fn geopackage_conversion(scan: &Scan, written: &WrittenTable) -> Conversion {
    let mut losses = Vec::new();
    // OBJECTID is the feature id, not a field, so the GeoPackage keeps it as
    // the fid that a relationship class is keyed on
    if scan
        .table(&written.name)
        .is_some_and(|table| !table.fields.iter().any(|field| field.name == "OBJECTID"))
    {
        losses.push(
            "OBJECTID is the geodatabase's feature id rather than a field, so it survives as the GeoPackage's fid and is not a column anything can be joined on by name".to_string(),
        );
    }
    Conversion {
        location: written.name.clone(),
        kind: ItemKind::FeatureCollection,
        detail: format!(
            "{} feature{}",
            written.feature_count,
            plural(written.feature_count as usize)
        ),
        destination: Some(format!("{GEOPACKAGE_FILE} layer {}", written.name)),
        losses,
    }
}

/// What became of one row of the report.
enum Placed {
    /// Written out, here.
    At(String),
    /// Not written out, for a reason this extraction has and the report does
    /// not.
    Left(String),
}

/// A loss the extraction itself took, which no verdict covers.
struct Conversion {
    location: String,
    kind: ItemKind,
    detail: String,
    /// Where it went, absent when it did not go anywhere. A conversion with no
    /// destination is a skip, and its `losses` are the reason for it.
    destination: Option<String>,
    losses: Vec<String>,
}

/// Why a thing the inventory judged was not written out. A row whose verdict
/// already says there is no home for it keeps the verdict's own reason: this
/// only ever answers for a row that could have been carried and was not.
fn left_behind(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::EmbeddedResource => {
            "an attachment reaches ptolemy on the feature it belongs to, and this one names no feature this extraction created, so there is nothing to hang it off"
        }
        ItemKind::Hierarchy => {
            "ptolemy has no container above a dataset, so there is nothing to create for the grouping itself; the classes it held each became a dataset"
        }
        ItemKind::Metadata => {
            "ptolemy takes a metadata record through a route of its own, which this extraction does not use"
        }
        _ => {
            "this extraction writes datasets, domains, subtypes, relationship classes, attribute rules, topology rules, features and attachments, and nothing else"
        }
    }
}

// ─── Attachments ────────────────────────────────────────────────────

/// What became of every blob table, whether or not this extraction carried it.
///
/// A row that cannot be attributed to a feature is skipped and said to be
/// skipped. It is never attached to something else: an attachment on the wrong
/// feature is a worse answer than an attachment that did not arrive, and the
/// whole point of carrying one is which feature it belongs to.
fn place_attachments(
    scan: &Scan,
    tables: &[(&str, &str)],
    written: &[features::AttachmentFile],
    placed: &mut Vec<(Item, Placed)>,
    conversions: &mut Vec<Conversion>,
) {
    let media = features::media_relationships(scan, tables);
    for relationship in scan
        .relationships
        .iter()
        .filter(|held| held.related_table_type == RelatedTableType::Media)
    {
        let item = verdict::attachment_item(scan, relationship);
        let carried = written
            .iter()
            .find(|file| file.source_table == relationship.right_table_name);
        match carried {
            Some(file) if file.carried > 0 => {
                placed.push((item, Placed::At(format!("attachments of {}", file.source_table))));
                if !file.orphans.is_empty() {
                    conversions.push(Conversion {
                        location: file.source_table.clone(),
                        kind: ItemKind::EmbeddedResource,
                        detail: format!("{} attachment{} carried", file.carried, plural(file.carried)),
                        destination: Some(format!("attachments of {}", file.source_table)),
                        losses: file.orphans.clone(),
                    });
                }
            }
            Some(file) => placed.push((
                item,
                Placed::Left(if file.orphans.is_empty() {
                    format!("{} holds no rows to attach", file.source_table)
                } else {
                    file.orphans.join("; ")
                }),
            )),
            None => placed.push((
                item,
                Placed::Left(format!(
                    "{} names a side this extraction did not turn into a dataset or a blob table, so there is no feature to attach anything to",
                    relationship.name
                )),
            )),
        }
    }
    for table in features::orphan_attachment_tables(scan, &media) {
        let Some(scanned) = scan.table(table) else {
            continue;
        };
        placed.push((
            verdict::orphan_attachment_item(scanned),
            Placed::Left(format!(
                "no media relationship points at {table}, so nothing in the geodatabase says which class its blobs belong to; verne will not guess it from the name and left them"
            )),
        ));
    }
}

// ─── Datasets, domains and subtypes ─────────────────────────────────

fn dataset_plans(
    scan: &Scan,
    operator: &str,
    placed: &mut Vec<(Item, Placed)>,
    conversions: &mut Vec<Conversion>,
) -> Vec<DatasetPlan> {
    let mut plans = Vec::new();
    for table in scan.user_tables() {
        let (geometry_type, dropped) = ptolemy_geometry(table);
        if !dropped.is_empty() {
            conversions.push(Conversion {
                location: table.name.clone(),
                kind: ItemKind::FeatureCollection,
                detail: format!("geometry type recorded as {geometry_type}"),
                destination: Some(format!("dataset {}", table.name)),
                losses: dropped,
            });
        }
        let (domains, subtypes) = semantics_of(scan, table, conversions);
        let schema = columns_of(table, &domains, conversions);
        placed.push((
            verdict::table_item(table),
            Placed::At(format!("dataset {}", table.name)),
        ));
        if let Some(item) = verdict::subtype_item(table) {
            let destination = if subtypes.is_empty() {
                Placed::Left(
                    "every subtype in the definition carries a code ptolemy cannot hold, so there was nothing left to create".into(),
                )
            } else {
                Placed::At(format!("subtypes of {}", table.name))
            };
            placed.push((item, destination));
        }
        let mut attribute_rules = Vec::new();
        for judged in verdict::attribute_rules(scan, table) {
            if let Some(rule) = judged.carried {
                placed.push((
                    judged.item,
                    Placed::At(format!("attribute rules of {}", table.name)),
                ));
                attribute_rules.push(rule);
            }
        }
        let (native_srid, native_crs_wkt) = match features::original_reference(table) {
            Some(OriginalRef::Code(PTOLEMY_SRID)) | None => (None, None),
            Some(OriginalRef::Code(code)) => (Some(code), None),
            Some(OriginalRef::Wkt(wkt)) => (None, Some(wkt)),
        };
        plans.push(DatasetPlan {
            source_table: table.name.clone(),
            layer: None,
            features: None,
            object_id_field: None,
            // a geodatabase keeps its drawing in the layer files beside it,
            // which verne does not read
            drawing_info: None,
            dataset: NewDataset {
                name: table.name.clone(),
                srid: PTOLEMY_SRID,
                geometry_type: geometry_type.to_string(),
                created_by: operator.to_string(),
                native_srid,
                native_crs_wkt,
                source_catalog_id: table.catalog_id.clone(),
            },
            schema,
            domains,
            subtypes,
            attribute_rules,
        });
    }
    place_domains(scan, &plans, placed, conversions);
    plans
}

/// The srid every dataset declares.
///
/// Not a guess and not the source's: ptolemy's commit reads every geometry it
/// is sent as EPSG:4326, and every geometry an extraction sends is transformed
/// into it, so 4326 is what the dataset holds. Declaring the source's code
/// instead would have the dataset say one thing and its features be another.
/// What the class was in is in the GeoPackage and in the log, and the report
/// names it as a loss.
const PTOLEMY_SRID: i32 = 4326;

/// The domains and subtypes that belong to one table's dataset.
fn semantics_of(
    scan: &Scan,
    table: &Table,
    conversions: &mut Vec<Conversion>,
) -> (Vec<NewDomain>, Vec<NewSubtype>) {
    let mut domains = Vec::new();
    for name in domains_used_by(table) {
        let Some(domain) = scan.domains.iter().find(|held| held.name == name) else {
            continue;
        };
        // the domain's own row says why ptolemy refuses it
        let Ok(carried) = verdict::carried_domain(domain) else {
            continue;
        };
        if let (_, Some(loss)) = verdict::domain_field_type(domain.field_type) {
            conversions.push(Conversion {
                location: domain.name.clone(),
                kind: ItemKind::AttributeSchema,
                detail: format!("domain field type recorded as {}", carried.field_type),
                destination: Some(format!("domains of {}", table.name)),
                losses: vec![loss],
            });
        }
        domains.push(carried);
    }
    let subtypes = subtypes_of(table, &domains, conversions);
    (domains, subtypes)
}

/// The table's columns as ptolemy's dataset schema holds them.
///
/// This is where a field alias lands. It is the only home the platform has for
/// one, and storing it is the whole of what happens to it: nothing displays it.
fn columns_of(
    table: &Table,
    domains: &[NewDomain],
    conversions: &mut Vec<Conversion>,
) -> NewSchema {
    let mut fields = Vec::new();
    let mut retyped = Vec::new();
    for field in &table.fields {
        let (field_type, approximated) = verdict::schema_field_type(&field.kind);
        if let Some(loss) = approximated {
            retyped.push(loss);
        }
        fields.push(NewField {
            name: field.name.clone(),
            field_type: field_type.to_string(),
            required: field.not_null,
            alias: field.alias.clone(),
            domain: field.domain.clone().filter(|name| {
                domains
                    .iter()
                    .any(|domain| domain.name == *name && domain.field_type == field_type)
            }),
        });
    }
    if !retyped.is_empty() {
        conversions.push(Conversion {
            location: table.name.clone(),
            kind: ItemKind::AttributeSchema,
            detail: format!(
                "{} column{} declared as the nearest type ptolemy has",
                retyped.len(),
                plural(retyped.len())
            ),
            destination: Some(format!("schema of {}", table.name)),
            losses: retyped,
        });
    }
    NewSchema { fields }
}

/// Every domain one table names, whether through a field binding or through a
/// subtype's per-field assignment, in a stable order and without repeats.
fn domains_used_by(table: &Table) -> Vec<String> {
    let bound = table.fields.iter().filter_map(|field| field.domain.clone());
    let assigned = table
        .definition
        .subtypes
        .iter()
        .flat_map(|subtype| subtype.fields.iter())
        .filter_map(|field| field.domain.clone());
    let mut names: Vec<String> = bound.chain(assigned).collect();
    names.sort();
    names.dedup();
    names
}

/// Log every domain once, against the datasets it went into. A geodatabase
/// holds one domain for the whole workspace and ptolemy holds one per dataset,
/// so a domain two tables use becomes two rows, and one no table uses has no
/// dataset to live in at all.
fn place_domains(
    scan: &Scan,
    plans: &[DatasetPlan],
    placed: &mut Vec<(Item, Placed)>,
    conversions: &mut Vec<Conversion>,
) {
    for domain in &scan.domains {
        let holders: Vec<&str> = plans
            .iter()
            .filter(|plan| plan.domains.iter().any(|held| held.name == domain.name))
            .map(|plan| plan.dataset.name.as_str())
            .collect();
        let item = verdict::domain_item(scan, domain);
        if verdict::carried_domain(domain).is_err() {
            continue;
        }
        if holders.is_empty() {
            placed.push((
                item,
                Placed::Left(
                    "ptolemy's domains hang off a dataset, and no field or subtype in this geodatabase is bound to this one, so there is no dataset to put it in".into(),
                ),
            ));
            continue;
        }
        if holders.len() > 1 {
            conversions.push(Conversion {
                location: domain.name.clone(),
                kind: ItemKind::AttributeSchema,
                detail: format!("one domain copied into {} datasets", holders.len()),
                destination: Some(format!("domains of {}", holders.join(", "))),
                losses: vec![format!(
                    "the geodatabase holds one {} for the whole workspace and ptolemy holds one per dataset, so {} separate copies were written and editing one of them no longer changes the others",
                    domain.name,
                    holders.len()
                )],
            });
        }
        placed.push((
            item,
            Placed::At(format!("domains of {}", holders.join(", "))),
        ));
    }
}

fn typed_default(table: &Table, field_name: &str, default: &str) -> Option<serde_json::Value> {
    let field = table.fields.iter().find(|field| field.name == field_name)?;
    match verdict::schema_field_type(&field.kind).0 {
        "integer" => default.parse::<i64>().ok().map(serde_json::Value::from),
        "float" => default.parse::<f64>().ok().map(serde_json::Value::from),
        "date" => Some(serde_json::Value::from(features::date_time_text(default))),
        _ => Some(serde_json::Value::String(default.to_string())),
    }
}

fn subtypes_of(
    table: &Table,
    domains: &[NewDomain],
    conversions: &mut Vec<Conversion>,
) -> Vec<NewSubtype> {
    let definition = &table.definition;
    let Some(field) = &definition.subtype_field else {
        return Vec::new();
    };
    let mut subtypes = Vec::new();
    let mut untyped = Vec::new();
    for subtype in &definition.subtypes {
        // ptolemy keys a subtype on an integer, so a code that is not one has
        // nothing to be written as
        let Ok(code) = subtype.code.parse::<i32>() else {
            conversions.push(Conversion {
                location: table.name.clone(),
                kind: ItemKind::AttributeSchema,
                detail: format!("subtype \"{}\" with code {}", subtype.name, subtype.code),
                destination: Some(format!("subtypes of {}", table.name)),
                losses: vec![format!(
                    "ptolemy's subtype code is an integer and this one is \"{}\", so the subtype was not written",
                    subtype.code
                )],
            });
            continue;
        };
        let mut default_values = serde_json::Map::new();
        let mut domain_assignments = BTreeMap::new();
        for info in &subtype.fields {
            if let Some(default) = &info.default_value {
                match typed_default(table, &info.name, default) {
                    Some(value) => {
                        default_values.insert(info.name.clone(), value);
                    }
                    None => untyped.push(format!("{}.{}", subtype.name, info.name)),
                }
            }
            if let Some(domain) = &info.domain
                && domains.iter().any(|held| held.name == *domain)
            {
                domain_assignments.insert(info.name.clone(), domain.clone());
            }
        }
        subtypes.push(NewSubtype {
            subtype_field: field.clone(),
            name: subtype.name.clone(),
            code,
            is_default: definition.default_subtype.as_deref() == Some(subtype.code.as_str()),
            default_values,
            domain_assignments,
        });
    }
    if !untyped.is_empty() {
        conversions.push(Conversion {
            location: table.name.clone(),
            kind: ItemKind::AttributeSchema,
            detail: format!("{} subtype default value{}", untyped.len(), plural(untyped.len())),
            destination: Some(format!("subtypes of {}", table.name)),
            losses: vec![format!(
                "the defaults ({}) are not values of their field's type, and ptolemy refuses a default of another type, so they were not written",
                untyped.join(", ")
            )],
        });
    }
    subtypes
}

// ─── Relationship classes ───────────────────────────────────────────

fn relationship_classes(
    scan: &Scan,
    plans: &[DatasetPlan],
    placed: &mut Vec<(Item, Placed)>,
) -> Vec<NewRelationship> {
    let mut classes = Vec::new();
    for relationship in scan
        .relationships
        .iter()
        .filter(|held| held.related_table_type != RelatedTableType::Media)
    {
        let item = verdict::relationship_item(relationship);
        match new_relationship(relationship, plans) {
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
    relationship: &Relationship,
    plans: &[DatasetPlan],
) -> Result<NewRelationship, String> {
    let origin = side(&relationship.left_table_name, plans)?;
    let destination = side(&relationship.right_table_name, plans)?;
    // the key ptolemy wants is the one on the destination side that holds the
    // origin's key
    let key = relationship.right_table_fields.first().ok_or_else(|| {
        format!(
            "{} names no field on its right side, and ptolemy's class is keyed on one",
            relationship.name
        )
    })?;
    Ok(NewRelationship {
        name: relationship.name.clone(),
        origin_dataset: origin,
        destination_dataset: destination,
        origin_foreign_key: key.clone(),
        cardinality: cardinality(relationship.cardinality).to_string(),
        forward_label: relationship.forward_path_label.clone(),
        backward_label: relationship.backward_path_label.clone(),
        is_composite: relationship.relationship_type == RelationshipType::Composite,
    })
}

/// The dataset one side of a class names, refused when nothing was extracted
/// for it: ptolemy takes two dataset ids and there is no id for a table that
/// never became a dataset.
fn side(name: &str, plans: &[DatasetPlan]) -> Result<String, String> {
    if plans.iter().any(|plan| plan.source_table == name) {
        Ok(name.to_string())
    } else {
        Err(format!(
            "{name} is not one of the tables this extraction turned into a dataset, and a relationship class in ptolemy names two dataset ids"
        ))
    }
}

fn cardinality(cardinality: Cardinality) -> &'static str {
    match cardinality {
        Cardinality::OneToOne => "one_to_one",
        Cardinality::OneToMany => "one_to_many",
        Cardinality::ManyToMany => "many_to_many",
    }
}

// ─── Type mapping ───────────────────────────────────────────────────

/// ptolemy's name for a table's geometry, and what calling it that drops.
///
/// Every type is mapped here rather than left to ptolemy, which reads a name it
/// does not know as `point` and says nothing about it.
fn ptolemy_geometry(table: &Table) -> (&'static str, Vec<String>) {
    let mut losses = Vec::new();
    let Some(geometry) = &table.geometry else {
        // a table with no geometry still needs a name in the column
        return ("geometry", losses);
    };
    if geometry.has_z {
        losses.push(
            "the class carries a Z ordinate and ptolemy's geometry_type names 2D shapes only, so the dataset does not declare it".to_string(),
        );
    }
    if geometry.has_m {
        losses.push(
            "the class carries an M ordinate and ptolemy's geometry_type names 2D shapes only, so the dataset does not declare it".to_string(),
        );
    }
    let name = match geometry.kind {
        Some("Point") => "point",
        Some("Line String") => "linestring",
        Some("Polygon") => "polygon",
        Some("Multi Point") => "multipoint",
        Some("Multi Line String") => "multilinestring",
        Some("Multi Polygon") => "multipolygon",
        Some("Geometry Collection") => "geometrycollection",
        // anything else is a shape ptolemy has no narrower word for
        _ => {
            losses.push(format!(
                "{} is a shape ptolemy has no name for, so the dataset is declared as holding any geometry",
                geometry.ogr_name()
            ));
            "geometry"
        }
    };
    (name, losses)
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plans(names: &[&str]) -> Vec<DatasetPlan> {
        names
            .iter()
            .map(|name| DatasetPlan {
                source_table: (*name).to_string(),
                layer: None,
                features: None,
                object_id_field: None,
                drawing_info: None,
                dataset: NewDataset {
                    name: (*name).to_string(),
                    srid: PTOLEMY_SRID,
                    geometry_type: "point".into(),
                    created_by: "operator".into(),
                    native_srid: None,
                    native_crs_wkt: None,
                    source_catalog_id: None,
                },
                schema: NewSchema { fields: Vec::new() },
                domains: Vec::new(),
                subtypes: Vec::new(),
                attribute_rules: Vec::new(),
            })
            .collect()
    }

    fn relationship(cardinality: Cardinality) -> Relationship {
        Relationship {
            name: "pads_wells".into(),
            left_table_name: "pads".into(),
            right_table_name: "wells".into(),
            mapping_table_name: None,
            left_table_fields: vec!["well_id".into()],
            right_table_fields: vec!["OBJECTID".into()],
            left_mapping_table_fields: Vec::new(),
            right_mapping_table_fields: Vec::new(),
            cardinality,
            relationship_type: RelationshipType::Association,
            related_table_type: RelatedTableType::Features,
            forward_path_label: "sits on well".into(),
            backward_path_label: "has pads".into(),
        }
    }

    #[test]
    fn an_ordinary_class_keeps_its_sides() {
        let plans = plans(&["pads", "wells"]);
        let class = new_relationship(&relationship(Cardinality::OneToMany), &plans).expect("kept");

        assert_eq!(class.origin_dataset, "pads");
        assert_eq!(class.destination_dataset, "wells");
        assert_eq!(class.origin_foreign_key, "OBJECTID");
        assert_eq!(class.forward_label, "sits on well");
    }

    #[test]
    fn only_a_composite_kind_sets_the_flag() {
        let plans = plans(&["pads", "wells"]);
        let carried = |kind: RelationshipType| {
            let mut held = relationship(Cardinality::OneToMany);
            held.relationship_type = kind;
            new_relationship(&held, &plans).expect("kept").is_composite
        };

        assert!(carried(RelationshipType::Composite));
        assert!(!carried(RelationshipType::Association));
    }

    /// ptolemy's class names two dataset ids, and a table that never became a
    /// dataset has none.
    #[test]
    fn a_class_naming_a_table_with_no_dataset_is_refused() {
        let plans = plans(&["pads"]);
        let refused =
            new_relationship(&relationship(Cardinality::OneToMany), &plans).expect_err("refused");
        assert!(
            refused.contains("wells is not one of the tables"),
            "{refused}"
        );
    }

    #[test]
    fn a_many_to_many_class_keeps_its_cardinality() {
        assert_eq!(cardinality(Cardinality::ManyToMany), "many_to_many");
        assert_eq!(cardinality(Cardinality::OneToOne), "one_to_one");
    }
}
