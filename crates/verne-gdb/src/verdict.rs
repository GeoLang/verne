//! Turning the scan into verdicts. Every judgement about what GeoLang can hold
//! is in this file, so it can be argued with in one place.

use geoplumb::elements::{
    Cardinality, DomainFieldType, DomainKind, FieldDomain, MergePolicy, RangeBound,
    RelatedTableType, Relationship, RelationshipType, SplitPolicy,
};
use verne_core::{
    COMPOSITE_LOSS, ClassRead, Item, ItemKind, JudgedAttributeRule, Losses, NewDomain,
    NewRelationship, NewRelationshipMapping, NewTopologyRule, Target, TopologyRuleKind, Verdict,
    generated_key_loss, judge_attribute_rule, ptolemy_domain,
};

use crate::features::{OriginalRef, date_time_text, original_reference};
use crate::scan::{CatalogItem, Scan, ScannedTopology, Table, TableRole};
use crate::topology::{Topology, TopologyRule};

/// Where anything that belongs to the geodatabase rather than to one table is
/// reported.
const ROOT: &str = "geodatabase root";

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

pub fn items(scan: &Scan) -> Vec<Item> {
    let mut items = Vec::new();
    feature_datasets(scan, &mut items);
    tables(scan, &mut items);
    drawn_classes(scan, &mut items);
    subtypes(scan, &mut items);
    domains(scan, &mut items);
    relationships(scan, &mut items);
    attachments(scan, &mut items);
    orphan_attachments(scan, &mut items);
    items.extend(
        scan.user_tables()
            .flat_map(|table| attribute_rules(scan, table))
            .map(|judged| judged.item),
    );
    items.extend(
        scan.topologies
            .iter()
            .map(|scanned| topology_item(&scanned.topology)),
    );
    items.extend(topology_rules(scan).into_iter().map(|judged| judged.item));
    layer_metadata(scan, &mut items);
    catalog(scan, &mut items);
    system_tables(scan, &mut items);
    versioning(&mut items);
    items
}

/// A feature dataset groups feature classes and holds them to one spatial
/// reference. ptolemy has no container above a dataset.
fn feature_datasets(scan: &Scan, items: &mut Vec<Item>) {
    for (name, members) in scan.feature_datasets() {
        items.push(Item::new(
            format!("\\{name}"),
            ItemKind::Hierarchy,
            format!(
                "feature dataset holding {} class{}: {}",
                members.len(),
                if members.len() == 1 { "" } else { "es" },
                members.join(", ")
            ),
            Verdict::approximated(
                Target::Ptolemy,
                Losses::one(
                    "ptolemy has no container above a dataset, so the grouping survives as a tag on each dataset rather than as a thing that can be opened, moved or granted as a whole",
                )
                .and(
                    "a feature dataset holds its members to one spatial reference, and nothing in ptolemy enforces that across datasets",
                ),
            ),
        ));
    }
}

/// Annotation and dimension classes: the geometry and fields are reported with
/// the other tables, so this row is about the graphics that come with them.
fn drawn_classes(scan: &Scan, items: &mut Vec<Item>) {
    for table in scan.user_tables() {
        let Some(kind) = table.definition.drawn_feature_type() else {
            continue;
        };
        items.push(Item::new(
            table.name.clone(),
            ItemKind::Styling,
            format!("{kind} graphics"),
            Verdict::unsupported(
                "the text, font, symbol and placement of an annotation or dimension class sit in a class extension that geoplumb does not read, so verne cannot see them at all; jung places labels itself from the text and an anchor, so a per-feature graphic placed by hand has nothing to be carried into either",
            ),
        ));
    }
}

/// Esri subtypes go to ptolemy's subtypes table. geoplumb does not model
/// them, so they come out of the layer definition XML.
fn subtypes(scan: &Scan, items: &mut Vec<Item>) {
    items.extend(scan.user_tables().filter_map(subtype_item));
}

/// The one subtype row for a table, absent when the table has no subtypes or
/// no field to key them on. Public to the crate so an extraction can ask for
/// the verdict on the thing it just wrote instead of guessing which row it was.
pub fn subtype_item(table: &Table) -> Option<Item> {
    let definition = &table.definition;
    if definition.subtypes.is_empty() {
        return None;
    }
    let field = definition.subtype_field.as_ref()?;
    let listed: Vec<String> = definition
        .subtypes
        .iter()
        .map(|subtype| format!("{} {}", subtype.code, subtype.name))
        .collect();
    let mut detail = format!(
        "{} subtype{} on {}.{}: {}",
        definition.subtypes.len(),
        plural(definition.subtypes.len()),
        table.name,
        field,
        listed.join(", ")
    );
    if let Some(default) = &definition.default_subtype {
        detail.push_str(&format!(", default {default}"));
    }

    let mut losses = Vec::new();
    let assigned: Vec<String> = definition
        .subtypes
        .iter()
        .flat_map(|subtype| subtype.fields.iter())
        .filter_map(|field| field.domain.clone())
        .collect();
    if !assigned.is_empty() {
        losses.push(format!(
            "the per-subtype domain assignments name domains ({}), and ptolemy's domain_assignments holds the id of a domain row, so the domains have to be loaded first and their names swapped for ids",
            dedup(assigned).join(", ")
        ));
    }
    Some(Item::new(
        table.name.clone(),
        ItemKind::AttributeSchema,
        detail,
        Verdict::with_losses(Target::Ptolemy, losses),
    ))
}

// ─── Attribute rules ────────────────────────────────────────────────

pub fn attribute_rules(scan: &Scan, table: &Table) -> Vec<JudgedAttributeRule> {
    let relationships: Vec<NewRelationship> = scan
        .relationships
        .iter()
        .filter(|held| !is_media(held))
        .filter_map(|relationship| carried_relationship(scan, relationship).ok())
        .collect();
    table
        .definition
        .attribute_rules
        .iter()
        .map(|rule| {
            judge_attribute_rule(
                &table.name,
                &rule.name,
                rule.typed(),
                &relationships,
                |class| {
                    let read = scan
                        .table_by_catalog_id(class)
                        .or_else(|| scan.user_tables().find(|table| table.name == class))?;
                    Some(match read.name == table.name {
                        true => ClassRead::OwnClass,
                        false => ClassRead::OtherClass(read.name.clone()),
                    })
                },
            )
        })
        .collect()
}

// ─── Topologies ─────────────────────────────────────────────────────

struct EsriTopologyRule {
    constant: &'static str,
    pro_name: &'static str,
    ptolemy: Option<TopologyRuleKind>,
}

const fn unchecked(constant: &'static str, pro_name: &'static str) -> EsriTopologyRule {
    EsriTopologyRule {
        constant,
        pro_name,
        ptolemy: None,
    }
}

const fn checked(
    constant: &'static str,
    pro_name: &'static str,
    kind: TopologyRuleKind,
) -> EsriTopologyRule {
    EsriTopologyRule {
        constant,
        pro_name,
        ptolemy: Some(kind),
    }
}

const TOPOLOGY_RULES: &[EsriTopologyRule] = &[
    checked(
        "esriTRTAreaNoOverlap",
        "Must Not Overlap",
        TopologyRuleKind::PolygonsMustNotOverlap,
    ),
    checked(
        "esriTRTAreaNoGaps",
        "Must Not Have Gaps",
        TopologyRuleKind::PolygonsMustNotHaveGaps,
    ),
    checked(
        "esriTRTAreaCoveredByArea",
        "Must Be Covered By",
        TopologyRuleKind::MustBeCoveredByFeature,
    ),
    checked(
        "esriTRTAreaCoveredByAreaClass",
        "Must Be Covered By Feature Class Of",
        TopologyRuleKind::MustBeCoveredByDataset,
    ),
    checked(
        "esriTRTLineNoSelfIntersect",
        "Must Not Self-Intersect",
        TopologyRuleKind::LinesMustNotSelfIntersect,
    ),
    checked(
        "esriTRTLineNoDangles",
        "Must Not Have Dangles",
        TopologyRuleKind::LinesMustNotHaveDangles,
    ),
    checked(
        "esriTRTLineEndpointCoveredByPoint",
        "Endpoint Must Be Covered By",
        TopologyRuleKind::LineEndpointsMustBeCoveredBy,
    ),
    unchecked(
        "esriTRTFeatureLargerThanClusterTolerance",
        "Must Be Larger Than Cluster Tolerance",
    ),
    unchecked("esriTRTAreaAreaCoverEachOther", "Must Cover Each Other"),
    unchecked(
        "esriTRTAreaNoOverlapArea",
        "Must Not Overlap With (Polygon)",
    ),
    unchecked(
        "esriTRTAreaBoundaryCoveredByLine",
        "Boundary Must Be Covered By",
    ),
    unchecked(
        "esriTRTAreaBoundaryCoveredByAreaBoundary",
        "Area Boundary Must Be Covered By Boundary Of",
    ),
    unchecked("esriTRTAreaContainPoint", "Contains Point"),
    unchecked("esriTRTAreaContainOnePoint", "Contains One Point"),
    unchecked(
        "esriTRTLineCoveredByAreaBoundary",
        "Must Be Covered By Boundary Of (Line)",
    ),
    unchecked("esriTRTLineInsideArea", "Must Be Inside"),
    unchecked("esriTRTLineNoOverlap", "Must Not Overlap (Line)"),
    unchecked("esriTRTLineNoIntersection", "Must Not Intersect"),
    unchecked("esriTRTLineNoPseudos", "Must Not Have Pseudo Nodes"),
    unchecked(
        "esriTRTLineCoveredByLineClass",
        "Must Be Covered By Feature Class Of (Line)",
    ),
    unchecked("esriTRTLineNoOverlapLine", "Must Not Overlap With (Line)"),
    unchecked("esriTRTLineNoSelfOverlap", "Must Not Self-Overlap"),
    unchecked(
        "esriTRTLineNoIntersectOrInteriorTouch",
        "Must Not Intersect Or Touch Interior",
    ),
    unchecked("esriTRTLineNoMultipart", "Must Be Single Part"),
    unchecked("esriTRTLineNoIntersectLine", "Must Not Intersect With"),
    unchecked(
        "esriTRTLineNoIntersectOrInteriorTouchLine",
        "Must Not Intersect Or Touch Interior With",
    ),
    unchecked(
        "esriTRTPointCoveredByAreaBoundary",
        "Must Be Covered By Boundary Of (Point)",
    ),
    unchecked(
        "esriTRTPointProperlyInsideArea",
        "Must Be Properly Inside Polygons",
    ),
    unchecked("esriTRTPointCoveredByLine", "Point Must Be Covered By Line"),
    unchecked(
        "esriTRTPointCoveredByLineEndpoint",
        "Must Be Covered By Endpoint Of",
    ),
    unchecked("esriTRTPointDisjoint", "Must Be Disjoint"),
    unchecked("esriTRTPointCoincidePoint", "Must Be Coincident With"),
];

pub struct JudgedTopologyRule {
    pub item: Item,
    pub carried: Option<NewTopologyRule>,
}

pub fn topology_item(topology: &Topology) -> Item {
    Item::new(
        topology.name.clone(),
        ItemKind::DataModel,
        format!(
            "topology over {}, cluster tolerance {}, {} rule{}",
            topology.feature_class_names.join(", "),
            topology.cluster_tolerance.as_deref().unwrap_or("not stated"),
            topology.rules.len(),
            plural(topology.rules.len())
        ),
        Verdict::approximated(
            Target::Ptolemy,
            Losses::one(
                "ptolemy has no topology above its rules, so the name that groups them is kept only in the extraction's sidecar and each rule is created on its own with the topology's cluster tolerance",
            )
            .and("the ranks that decide which class moves when vertices snap (Weight, XYRank, ZRank) have no field in ptolemy, which reports a violation and moves nothing")
            .and("the errors, exceptions and dirty areas the topology recorded are not carried: ptolemy stores none and refuses a write that breaks a rule"),
        ),
    )
}

pub fn topology_rules(scan: &Scan) -> Vec<JudgedTopologyRule> {
    scan.topologies
        .iter()
        .flat_map(|topology| {
            topology
                .topology
                .rules
                .iter()
                .map(|rule| judge_topology_rule(scan, topology, rule))
        })
        .collect()
}

fn judge_topology_rule(
    scan: &Scan,
    scanned: &ScannedTopology,
    rule: &TopologyRule,
) -> JudgedTopologyRule {
    let known = TOPOLOGY_RULES
        .iter()
        .find(|known| known.constant == rule.rule_type);
    let class = |id: &Option<String>| -> String {
        let id = id.as_deref().unwrap_or("not stated");
        match scan.table_by_class_id(id) {
            Ok(table) => table.name.clone(),
            Err(_) => format!("class id {id}"),
        }
    };
    let mut detail = format!(
        "topology rule {} on {}",
        known.map_or(rule.rule_type.as_str(), |known| known.pro_name),
        class(&rule.origin_class_id)
    );
    if rule.destination_class_id != rule.origin_class_id {
        detail.push_str(&format!(" with {}", class(&rule.destination_class_id)));
    }
    if let Some(id) = &rule.rule_id {
        detail.push_str(&format!(", rule id {id}"));
    }
    let carried = carried_topology_rule(scan, scanned, rule, known);
    JudgedTopologyRule {
        item: Item::new(
            scanned.topology.name.clone(),
            ItemKind::DataModel,
            detail,
            match &carried {
                Ok(_) => Verdict::with_losses(
                    Target::Ptolemy,
                    rule.name
                        .iter()
                        .map(|name| format!("the rule's name (\"{name}\") has no field in ptolemy"))
                        .collect(),
                ),
                Err(reason) => Verdict::unsupported(reason),
            },
        ),
        carried: carried.ok(),
    }
}

fn carried_topology_rule(
    scan: &Scan,
    scanned: &ScannedTopology,
    rule: &TopologyRule,
    known: Option<&EsriTopologyRule>,
) -> Result<NewTopologyRule, String> {
    let kind = known.and_then(|known| known.ptolemy).ok_or_else(|| {
        format!(
            "{} has no check in ptolemy",
            known.map_or(rule.rule_type.as_str(), |known| known.pro_name)
        )
    })?;
    let class = |side: &str, id: &Option<String>| -> Result<&Table, String> {
        let id = id
            .as_deref()
            .ok_or_else(|| format!("the rule names no {side} class"))?;
        scan.table_by_class_id(id)
    };
    let subtype = |side: &str, all: &Option<String>, code: &Option<String>| match all.as_deref() {
        Some("true") => Ok(None),
        Some("false") => code
            .as_deref()
            .and_then(|code| code.parse::<i32>().ok())
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "the rule is limited to one {side} subtype and names no integer code for it"
                )
            }),
        _ => Err(format!(
            "the rule does not say whether it covers every {side} subtype"
        )),
    };
    let origin = class("origin", &rule.origin_class_id)?;
    let takes_covering_class = matches!(
        kind,
        TopologyRuleKind::MustBeCoveredByFeature
            | TopologyRuleKind::MustBeCoveredByDataset
            | TopologyRuleKind::LineEndpointsMustBeCoveredBy
    );
    let (covering_dataset, covering_subtype_code) = match takes_covering_class {
        true => (
            Some(
                class("destination", &rule.destination_class_id)?
                    .name
                    .clone(),
            ),
            subtype(
                "destination",
                &rule.all_destination_subtypes,
                &rule.destination_subtype,
            )?,
        ),
        false => (None, None),
    };
    let subtype_code = subtype("origin", &rule.all_origin_subtypes, &rule.origin_subtype)?;
    let tolerance = scanned
        .topology
        .cluster_tolerance
        .as_deref()
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|tolerance| tolerance.is_finite() && *tolerance >= 0.0)
        .ok_or("the topology states no cluster tolerance verne can read, and ptolemy checks a rule within one")?;
    let (tolerance_srid, tolerance_crs_wkt) = match original_reference(origin) {
        Some(OriginalRef::Code(code)) => (Some(code), None),
        Some(OriginalRef::Wkt(wkt)) => (None, Some(wkt)),
        None => {
            return Err(format!(
                "{} names no spatial reference, so the unit of the cluster tolerance is not known",
                origin.name
            ));
        }
    };
    clean_source(scanned, rule)?;
    Ok(NewTopologyRule {
        topology: scanned.topology.name.clone(),
        rule: kind,
        dataset: origin.name.clone(),
        subtype_code,
        covering_dataset,
        covering_subtype_code,
        tolerance,
        tolerance_srid,
        tolerance_crs_wkt,
    })
}

fn clean_source(scanned: &ScannedTopology, rule: &TopologyRule) -> Result<(), String> {
    let recorded = scanned.recorded_errors.as_ref().ok_or(
        "the topology has no TopologyID, which names the classes holding its errors, so verne cannot tell whether the data breaks the rule",
    )?;
    let rule_id = rule
        .rule_id
        .as_deref()
        .and_then(|id| id.parse::<i64>().ok())
        .ok_or("the rule has no RuleID, so its recorded errors cannot be told apart")?;
    if recorded.dirty_areas > 0 {
        return Err(format!(
            "the topology has {} dirty area{}, which are edits ArcGIS has not validated, so the rule's errors are not known; validate the topology in ArcGIS and extract again",
            recorded.dirty_areas,
            plural_u64(recorded.dirty_areas)
        ));
    }
    match recorded.by_rule_id.get(&rule_id) {
        None => Ok(()),
        Some(found) => Err(format!(
            "the topology has {} error{} and {} exception{} recorded against the rule, and ptolemy creates a rule only over data that keeps it",
            found.errors,
            plural_u64(found.errors),
            found.exceptions,
            plural_u64(found.exceptions)
        )),
    }
}

/// ptolemy's name for the field type a domain applies to, and what is lost
/// where its four names do not reach.
pub fn domain_field_type(field_type: DomainFieldType) -> (&'static str, Option<String>) {
    match field_type {
        DomainFieldType::String => ("string", None),
        DomainFieldType::Int16 | DomainFieldType::Int32 => ("integer", None),
        DomainFieldType::Float32 | DomainFieldType::Float64 => ("float", None),
        DomainFieldType::DateTime => ("date", None),
        DomainFieldType::Binary => (
            "string",
            Some("the domain constrains a Binary field, and ptolemy's domains constrain a string, an integer, a float or a date, so it was recorded as a string".to_string()),
        ),
    }
}

/// ptolemy's name for a column's own type on a dataset schema, and what
/// calling it that drops.
///
/// A different question from [`domain_field_type`] and a different set of
/// names: a domain constrains one of four types, while a
/// schema field is a seven-variant enum ptolemy rejects an unknown name for. Both
/// are here because both are statements about what the platform can say.
pub fn schema_field_type(kind: &str) -> (&'static str, Option<String>) {
    match kind {
        "String" => ("string", None),
        "Integer" | "Integer(Int16)" | "Integer64" => ("integer", None),
        "Real" | "Real(Float32)" => ("float", None),
        "DateTime" => ("date", None),
        "Date" | "Time" => (
            "string",
            Some(format!(
                "a {kind} column, and ptolemy's date type holds a day and a time together, so it is declared a string and only the format of the text says it is a {kind}"
            )),
        ),
        "Binary" => (
            "string",
            Some(
                "a Binary column, and ptolemy has no field type for bytes, so the schema declares a string; the bytes themselves are a separate matter, reported with the table".to_string(),
            ),
        ),
        other => (
            "string",
            Some(format!(
                "a {other} column, which is none of ptolemy's seven schema field types, so it is declared a string"
            )),
        ),
    }
}

fn dedup(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values.dedup();
    values
}

/// An attachment relationship and the blob table behind it go to ptolemy's
/// attachments table, each blob on the feature it belongs to.
fn attachments(scan: &Scan, items: &mut Vec<Item>) {
    items.extend(
        scan.relationships
            .iter()
            .filter(is_media)
            .map(|relationship| attachment_item(scan, relationship)),
    );
}

/// The row for one attachment relationship. Public to the crate so an
/// extraction asks for the verdict on the thing it just wrote rather than
/// guessing which row it was.
pub fn attachment_item(scan: &Scan, relationship: &Relationship) -> Item {
    let table = scan.table(&relationship.right_table_name);
    let mut detail = format!(
        "{}: attachments on {}",
        relationship.name, relationship.left_table_name
    );
    if let Some(table) = table {
        detail.push_str(&format!(
            ", held in {} ({} row{})",
            table.name,
            table.features,
            plural_u64(table.features)
        ));
    }
    Item::new(
        relationship.right_table_name.clone(),
        ItemKind::EmbeddedResource,
        detail,
        Verdict::with_losses(Target::Ptolemy, attachment_losses(table)),
    )
}

/// What an Esri attachment loses on the way to ptolemy's attachments table.
///
/// The blob, the file name and the content type each have a column there and
/// arrive whole; the size is recomputed from the bytes. Everything else the
/// row held is what this has to name.
fn attachment_losses(table: Option<&Table>) -> Vec<String> {
    let mut losses = vec![
        "an attachment in ptolemy hangs off a feature on one branch, so it reaches the branch the load created and a second branch of the same dataset shows the feature without it".to_string(),
        "ptolemy takes the bytes as base64 inside a JSON request body of at most 32 MB, so a file over about 24 MB is not stored, and the load prints its name and continues".to_string(),
    ];
    // the columns beside the blob have no field on ptolemy's attachment, so
    // they reach the metadata JSON and stop there
    if let Some(table) = table {
        let kept = ["DATA", "ATT_NAME", "CONTENT_TYPE", "DATA_SIZE"];
        let others: Vec<&str> = table
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .filter(|name| !kept.contains(name))
            .collect();
        if !others.is_empty() {
            losses.push(format!(
                "the row's other column{} ({}) have no field on ptolemy's attachment, so they are written into its free-form metadata JSON, which nothing in the platform reads",
                plural(others.len()),
                others.join(", ")
            ));
        }
    }
    losses
}

/// A blob table no media relationship points at. Nothing verne found may go
/// unmentioned, so it gets a row saying exactly that.
fn orphan_attachments(scan: &Scan, items: &mut Vec<Item>) {
    let related: Vec<&str> = scan
        .relationships
        .iter()
        .filter(is_media)
        .map(|relationship| relationship.right_table_name.as_str())
        .collect();
    items.extend(
        scan.tables
            .iter()
            .filter(|table| table.role == TableRole::Attachment)
            .filter(|table| !related.contains(&table.name.as_str()))
            .map(orphan_attachment_item),
    );
}

/// The row for a blob table with nothing pointing at it.
pub fn orphan_attachment_item(table: &Table) -> Item {
    Item::new(
        table.name.clone(),
        ItemKind::EmbeddedResource,
        format!(
            "attachment table with no relationship pointing at it, {} row{}",
            table.features,
            plural_u64(table.features)
        ),
        Verdict::approximated(
            Target::Ptolemy,
            Losses::one(
                "the blobs can go to ptolemy's attachments, but nothing in the geodatabase says which class they belong to, so the link has to be guessed from the table's name",
            ),
        ),
    )
}

fn is_media(relationship: &&Relationship) -> bool {
    relationship.related_table_type == RelatedTableType::Media
}

/// An ISO or FGDC record on a layer, which verne does not read.
fn layer_metadata(scan: &Scan, items: &mut Vec<Item>) {
    for table in scan.user_tables().filter(|table| table.metadata) {
        items.push(Item::new(
            table.name.clone(),
            ItemKind::Metadata,
            "ISO or FGDC metadata record".to_string(),
            Verdict::unsupported(
                "the record is not read: verne writes no dataset metadata, so ptolemy's description, source, licence, attribution and keywords stay empty and the record's lineage, contacts, extents, dates and the standard it follows are not carried either",
            ),
        ));
    }
}

/// Catalogue items geoplumb reads no definition for. Naming them is the whole of
/// what verne can do here.
fn catalog(scan: &Scan, items: &mut Vec<Item>) {
    for item in &scan.catalog {
        let named = if item.name.is_empty() {
            "unnamed".to_string()
        } else {
            item.name.clone()
        };
        if item.kind == "DERasterDataset" {
            items.push(Item::new(
                named.clone(),
                ItemKind::RasterOverlay,
                format!("{named} ({})", item.kind),
                Verdict::approximated(
                    Target::Terrano,
                    Losses::one(
                        "terrano holds it as a GeoTIFF, and verne does not open the raster, so its size, bands, nodata and georeferencing are unverified",
                    )
                    .and(
                        "the pyramids and the raster catalogue the geodatabase keeps around it are the container's own, and a GeoTIFF carries neither",
                    ),
                ),
            ));
            continue;
        }
        if item.is_parcel_fabric() {
            items.push(parcel_fabric_item(scan, item));
            continue;
        }
        items.push(Item::new(
            named.clone(),
            ItemKind::DataModel,
            format!("{named} ({})", item.kind),
            Verdict::unsupported(
                "geoplumb's file geodatabase reader reads no definition for this kind of item, so verne can name it and nothing else; what it holds cannot be judged from what the reader gives",
            ),
        ));
    }
}

pub fn parcel_fabric_classes<'a>(scan: &'a Scan, fabric: &CatalogItem) -> Vec<&'a Table> {
    scan.user_tables()
        .filter(|table| {
            fabric.feature_dataset.is_some()
                && table.definition.feature_dataset() == fabric.feature_dataset.as_deref()
                // ArcGIS adds this field to the parcel, line, point and connection classes of a fabric
                && has_field(table, "CreatedByRecord")
        })
        .collect()
}

fn has_field(table: &Table, name: &str) -> bool {
    table
        .fields
        .iter()
        .any(|field| field.name.eq_ignore_ascii_case(name))
}

pub fn parcel_fabric_item(scan: &Scan, fabric: &CatalogItem) -> Item {
    const COGO_FIELDS: [&str; 5] = ["Direction", "Distance", "Radius", "ArcLength", "Radius2"];
    let classes = parcel_fabric_classes(scan, fabric);
    let names: Vec<&str> = classes.iter().map(|table| table.name.as_str()).collect();
    if names.is_empty() {
        return Item::new(
            fabric.name.clone(),
            ItemKind::DataModel,
            "parcel fabric",
            Verdict::unsupported(
                "no class in the fabric's feature dataset has the CreatedByRecord field ArcGIS gives parcel classes, so verne cannot tell which classes are the fabric's",
            ),
        );
    }
    let mut losses = Losses::one(
        "ptolemy has no dataset that controls others, so each class loads as a separate dataset and ptolemy does not build parcels from lines",
    )
    .and("CreatedByRecord and RetiredByRecord load as text with the GlobalID of a record, and ptolemy does not hide a feature that has a RetiredByRecord, so historic parcels show with the current ones")
    .and("Esri does not document the XML of a fabric's definition, so its parcel types, its version and whether its topology is enabled are not read")
    .and("ptolemy has no least squares adjustment, so the accuracy fields and the adjustment classes load as data and the fabric cannot be adjusted again");
    let measured: Vec<&str> = classes
        .iter()
        .filter(|table| COGO_FIELDS.iter().all(|field| has_field(table, field)))
        .map(|table| table.name.as_str())
        .collect();
    if !measured.is_empty() {
        losses = losses.and(format!(
            "the COGO fields ({}) of {} load as numbers, and ptolemy does not compare them with the line's geometry",
            COGO_FIELDS.join(", "),
            measured.join(", ")
        ));
    }
    Item::new(
        fabric.name.clone(),
        ItemKind::DataModel,
        format!("parcel fabric over {}", names.join(", ")),
        Verdict::approximated(Target::Ptolemy, losses),
    )
}

/// Versioning and archiving are enterprise geodatabase features. A file
/// geodatabase cannot have them, so there is nothing to carry or lose.
fn versioning(items: &mut Vec<Item>) {
    items.push(Item::new(
        ROOT,
        ItemKind::Temporal,
        "versioning and archiving",
        Verdict::not_applicable(
            "a file geodatabase has neither: both are enterprise geodatabase features, so nothing here needs geogit's branches or ptolemy's valid time",
        ),
    ));
}

fn tables(scan: &Scan, items: &mut Vec<Item>) {
    items.extend(scan.user_tables().map(table_item));
}

/// The row for one feature class or table.
pub fn table_item(table: &Table) -> Item {
    Item::new(
        table.name.clone(),
        ItemKind::FeatureCollection,
        detail(table),
        Verdict::with_losses(Target::Ptolemy, table_losses(table)),
    )
}

fn detail(table: &Table) -> String {
    let count = table.features;
    let mut detail = match table.geometry_name() {
        Some(geometry) => format!("{geometry}, {count} feature{}", plural_u64(count)),
        None => format!("table, {count} row{}", plural_u64(count)),
    };
    detail.push_str(&format!(
        ", {} field{}",
        table.fields.len(),
        plural(table.fields.len())
    ));
    // the graphics of an annotation class get a row of their own, so this row
    // must not read as though the whole class came across
    if table.definition.drawn_feature_type().is_some() {
        detail.push_str(", graphics reported below");
    }
    // a field bound to a domain is named with it, so the row says which fields
    // the domain rows below are about
    let named: Vec<String> = table
        .fields
        .iter()
        .map(|field| match &field.domain {
            Some(domain) => format!("{} -> {domain}", field.name),
            None => field.name.clone(),
        })
        .collect();
    if !named.is_empty() {
        detail.push_str(&format!(" ({})", named.join(", ")));
    }
    detail
}

fn plural_u64(count: u64) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn table_losses(table: &Table) -> Vec<String> {
    let mut losses = Vec::new();
    let aliased: Vec<String> = table
        .fields
        .iter()
        .filter_map(|field| {
            field
                .alias
                .as_ref()
                .map(|alias| format!("{} \"{alias}\"", field.name))
        })
        .collect();
    if !aliased.is_empty() {
        losses.push(format!(
            "the field aliases ({}) reach ptolemy on the dataset schema and are stored there, and nothing in the platform displays one, so the label a reader knows the column by is kept but never shown",
            aliased.join(", ")
        ));
    }
    let retyped: Vec<String> = table
        .fields
        .iter()
        .filter(|field| schema_field_type(&field.kind).1.is_some())
        .map(|field| format!("{} ({})", field.name, field.kind))
        .collect();
    if !retyped.is_empty() {
        losses.push(format!(
            "the schema cannot name the type of {} exactly: ptolemy's field types are string, integer, float, boolean, array, object and date, so {} declared as the nearest of those",
            retyped.join(", "),
            if retyped.len() == 1 { "it is" } else { "they are" }
        ));
    }
    let binary: Vec<&str> = table
        .fields
        .iter()
        .filter(|field| field.kind == "Binary")
        .map(|field| field.name.as_str())
        .collect();
    if !binary.is_empty() {
        losses.push(format!(
            "the binary field{} ({}) hold{} bytes, and ptolemy's properties column is JSONB, so no value out of {} is committed with the feature; bytes reach ptolemy only where an attachment relationship points at them",
            plural(binary.len()),
            binary.join(", "),
            if binary.len() == 1 { "s" } else { "" },
            if binary.len() == 1 { "it" } else { "them" }
        ));
    }
    // ptolemy's commit reads every geometry it is given as EPSG:4326, whatever
    // the dataset's srid column says, so a class in anything else is
    // transformed on the way in. A table with no geometry has nothing to
    // transform.
    if table.geometry.is_some() {
        losses.extend(reprojection_losses(table));
    }
    if table.geometry.is_none() {
        losses.push(
            "this is a table with no geometry; ptolemy's insert takes one and its column accepts a null, but a null geometry there is how a deleted version reads, so every row is committed with an empty geometry collection in place of no geometry at all".to_string(),
        );
    }
    losses
}

/// What getting a class's geometry into the only spatial reference ptolemy
/// stores costs it.
///
/// ptolemy's commit hands every WKB it is given to `ST_GeomFromWKB(..., 4326)`,
/// so 4326 is not a default it could be talked out of: it is the only thing the
/// column ever holds. A class in anything else is therefore transformed, and
/// the transformation is the loss. A class with no spatial reference at all
/// cannot be transformed and is not sent, because the alternative is committing
/// metres or feet to be read as degrees.
fn reprojection_losses(table: &Table) -> Vec<String> {
    if table.crs.is_none() {
        return vec![
            "this class names no spatial reference, and ptolemy reads every geometry it is committed as EPSG:4326, so its coordinates would be read as degrees whatever they are; there is nothing to transform out of and none of its features are sent at all".to_string(),
        ];
    }
    if table.srid == Some(4326) {
        return Vec::new();
    }
    let named = match (&table.crs, table.srid) {
        (Some(name), Some(code)) => format!("{name} (EPSG:{code})"),
        (Some(name), None) => format!("{name}, which no EPSG code names"),
        _ => "its own spatial reference".to_string(),
    };
    vec![match table.srid {
        Some(code) => format!(
            "ptolemy serves geometry as EPSG:4326, so the working copy of this class is transformed out of {named} by geoplumb before it is committed. every vertex of that copy is recomputed rather than carried across, and a change of datum is only as good as the transformation projicio finds for the pair. the coordinates as recorded ride on each insert as EPSG:{code} and are stored beside the working copy, read back exactly by feature, so the transform costs the copy every query serves and not the record"
        ),
        None => format!(
            "ptolemy serves geometry as EPSG:4326, so the working copy of this class is transformed out of {named} by geoplumb before it is committed. every vertex of that copy is recomputed rather than carried across, and a change of datum is only as good as the transformation projicio finds for the pair. no single EPSG code names this reference, so the coordinates as recorded ride on each insert with the reference's full WKT definition and are stored beside the working copy, read back exactly by feature"
        ),
    }]
}

/// A domain goes to ptolemy's domains table: coded values as JSON, a range as
/// two double precision bounds. What is left is what those columns do not have.
fn domains(scan: &Scan, items: &mut Vec<Item>) {
    items.extend(scan.domains.iter().map(|domain| domain_item(scan, domain)));
}

pub fn carried_domain(domain: &FieldDomain) -> Result<NewDomain, String> {
    let (field_type, _) = domain_field_type(domain.field_type);
    let carried = match &domain.kind {
        DomainKind::Coded(values) => NewDomain::coded(
            domain.name.clone(),
            field_type,
            values
                .iter()
                .map(|value| (typed_code(field_type, &value.code), value.label.clone())),
        ),
        DomainKind::Range { minimum, maximum } if field_type == "date" => NewDomain::date_range(
            domain.name.clone(),
            date_bound(minimum),
            date_bound(maximum),
        ),
        DomainKind::Range { minimum, maximum } => NewDomain::range(
            domain.name.clone(),
            field_type,
            numeric_bound(minimum),
            numeric_bound(maximum),
        ),
    };
    ptolemy_domain(&carried)?;
    Ok(carried)
}

fn typed_code(field_type: &str, code: &str) -> serde_json::Value {
    let number = match field_type {
        "integer" => code.parse::<i64>().ok().map(serde_json::Value::from),
        "float" => code.parse::<f64>().ok().map(serde_json::Value::from),
        _ => None,
    };
    number.unwrap_or_else(|| serde_json::Value::from(code))
}

fn numeric_bound(bound: &RangeBound) -> Option<f64> {
    match bound {
        RangeBound::Integer(value) => Some(f64::from(*value)),
        RangeBound::Real(value) => Some(*value),
        RangeBound::DateTime(_) => None,
    }
}

fn date_bound(bound: &RangeBound) -> Option<String> {
    match bound {
        RangeBound::DateTime(value) => Some(date_time_text(&value.to_string())),
        RangeBound::Integer(_) | RangeBound::Real(_) => None,
    }
}

/// The row for one domain. The scan is needed as well as the domain: which
/// fields are bound to it is part of both the detail and the loss.
pub fn domain_item(scan: &Scan, domain: &FieldDomain) -> Item {
    let users = scan.domain_users(&domain.name);
    Item::new(
        ROOT,
        ItemKind::AttributeSchema,
        domain_detail(domain, &users),
        match carried_domain(domain) {
            Ok(carried) => Verdict::with_losses(
                Target::Ptolemy,
                domain_losses(domain, &unbound_users(scan, &carried)),
            ),
            Err(reason) => Verdict::unsupported(format!("ptolemy refuses the domain: {reason}")),
        },
    )
}

fn domain_detail(domain: &FieldDomain, users: &[String]) -> String {
    let mut detail = format!(
        "Domain \"{}\" ({})",
        domain.name,
        domain.field_type.ogr_type()
    );
    match &domain.kind {
        DomainKind::Coded(values) if values.is_empty() => {
            // a coded domain that constrains a field to nothing is a real thing
            // to find in a geodatabase, and "coded: " with an empty list after
            // it reads as verne having failed to print rather than as the file
            // saying so
            detail.push_str(", coded, no values");
        }
        DomainKind::Coded(values) => {
            let listed: Vec<String> = values
                .iter()
                .map(|value| format!("{}={}", value.code, value.label))
                .collect();
            detail.push_str(&format!(", coded: {}", listed.join(", ")));
        }
        DomainKind::Range { minimum, maximum } => {
            detail.push_str(&format!(
                ", range: {} to {}",
                bound_text(minimum),
                bound_text(maximum)
            ));
        }
    }
    if !users.is_empty() {
        detail.push_str(&format!(", used by {}", users.join(", ")));
    }
    detail
}

fn bound_text(bound: &RangeBound) -> String {
    match bound {
        RangeBound::Integer(value) => value.to_string(),
        RangeBound::Real(value) => value.to_string(),
        RangeBound::DateTime(value) => value.to_string(),
    }
}

fn unbound_users(scan: &Scan, domain: &NewDomain) -> Vec<String> {
    scan.user_tables()
        .flat_map(|table| {
            table
                .fields
                .iter()
                .filter(|field| {
                    field.domain.as_deref() == Some(&domain.name)
                        && schema_field_type(&field.kind).0 != domain.field_type
                })
                .map(|field| format!("{}.{} ({})", table.name, field.name, field.kind))
        })
        .collect()
}

fn domain_losses(domain: &FieldDomain, unbound: &[String]) -> Vec<String> {
    let mut losses = Vec::new();
    if !unbound.is_empty() {
        losses.push(format!(
            "{} {} bound to this domain and {} declared another type in ptolemy, which binds a domain only to a field of its type, so the values there are not checked against it",
            unbound.join(" and "),
            if unbound.len() == 1 { "is" } else { "are" },
            if unbound.len() == 1 { "is" } else { "are" }
        ));
    }
    if !domain.description.is_empty() {
        losses.push(format!(
            "the description (\"{}\") has a column in ptolemy's domains table, but the create route does not take one, so it cannot be written through the API",
            domain.description
        ));
    }
    let policy_loss = |what: &str, policy: String, done: &str| {
        format!(
            "the {what} policy ({policy}) says what happens to the value when a feature is {done}, and ptolemy's domains table has no column for it"
        )
    };
    if domain.split_policy != SplitPolicy::DefaultValue {
        losses.push(policy_loss(
            "split",
            domain.split_policy.to_string(),
            "split",
        ));
    }
    if domain.merge_policy != MergePolicy::DefaultValue {
        losses.push(policy_loss(
            "merge",
            domain.merge_policy.to_string(),
            "merged",
        ));
    }
    losses
}

fn relationships(scan: &Scan, items: &mut Vec<Item>) {
    // an attachment relationship is reported with its blob table instead
    items.extend(
        scan.relationships
            .iter()
            .filter(|held| !is_media(held))
            .map(|relationship| relationship_item(scan, relationship)),
    );
}

/// The row for one relationship class. Only for a class that is not an
/// attachment: a media class is reported with its blob table.
pub fn relationship_item(scan: &Scan, relationship: &Relationship) -> Item {
    Item::new(
        ROOT,
        ItemKind::Relationship,
        relationship_detail(relationship),
        match carried_relationship(scan, relationship) {
            Ok(class) => Verdict::with_losses(Target::Ptolemy, relationship_losses(scan, &class)),
            Err(reason) => Verdict::unsupported(reason),
        },
    )
}

fn relationship_detail(relationship: &Relationship) -> String {
    let side = |table: &str, fields: &[String]| match fields.first() {
        Some(field) => format!("{table}.{field}"),
        None => table.to_string(),
    };
    let mut detail = format!(
        "{}: {} -> {}, {}, {}",
        relationship.name,
        side(
            &relationship.left_table_name,
            &relationship.left_table_fields
        ),
        side(
            &relationship.right_table_name,
            &relationship.right_table_fields
        ),
        relationship.cardinality,
        relationship.relationship_type,
    );
    if let Some(mapping) = &relationship.mapping_table_name {
        detail.push_str(&format!(", through {mapping}"));
    }
    let labels: Vec<&str> = [
        &relationship.forward_path_label,
        &relationship.backward_path_label,
    ]
    .into_iter()
    .map(String::as_str)
    .filter(|label| !label.is_empty())
    .collect();
    if !labels.is_empty() {
        detail.push_str(&format!(", labels \"{}\"", labels.join("\" / \"")));
    }
    detail
}

fn key_field(scan: &Scan, table_name: &str, key: Option<&String>) -> Result<String, String> {
    let table = scan
        .user_tables()
        .find(|table| table.name == table_name)
        .ok_or_else(|| {
            format!(
                "{table_name} is not one of the tables verne loads, and a relationship class in ptolemy needs a dataset for each of its tables"
            )
        })?;
    let key = key.ok_or_else(|| format!("the class names no key field of {table_name}"))?;
    table
        .fields
        .iter()
        .filter(|field| field.kind != "Binary")
        .map(|field| &field.name)
        .chain(&table.definition.object_id_field)
        .find(|name| name.eq_ignore_ascii_case(key))
        .cloned()
        .ok_or_else(|| {
            format!("the class is keyed on {table_name}.{key}, which is not a field verne loads")
        })
}

pub fn carried_relationship(
    scan: &Scan,
    relationship: &Relationship,
) -> Result<NewRelationship, String> {
    let origin = &relationship.left_table_name;
    let destination = &relationship.right_table_name;
    let destination_keys = &relationship.right_table_fields;
    let (origin_foreign_key, mapping) = match (
        &relationship.mapping_table_name,
        relationship.right_mapping_table_fields.first(),
    ) {
        (None, None) => (
            key_field(scan, destination, destination_keys.first())?,
            None,
        ),
        (Some(table), destination_foreign_key) => (
            key_field(scan, table, relationship.left_mapping_table_fields.first())?,
            Some(NewRelationshipMapping {
                dataset: table.clone(),
                destination_primary_key: key_field(scan, destination, destination_keys.first())?,
                destination_foreign_key: key_field(scan, table, destination_foreign_key)?,
            }),
        ),
        // geoplumb gives an attributed one to many class both keys as right_table_fields, and its mapping table has the name of the class
        (None, Some(destination_foreign_key)) => {
            let table = &relationship.name;
            (
                key_field(scan, table, destination_keys.first())?,
                Some(NewRelationshipMapping {
                    dataset: table.clone(),
                    destination_primary_key: key_field(scan, destination, destination_keys.get(1))?,
                    destination_foreign_key: key_field(scan, table, Some(destination_foreign_key))?,
                }),
            )
        }
    };
    Ok(NewRelationship {
        name: relationship.name.clone(),
        origin_dataset: origin.clone(),
        destination_dataset: destination.clone(),
        origin_primary_key: key_field(scan, origin, relationship.left_table_fields.first())?,
        origin_foreign_key,
        mapping,
        cardinality: match relationship.cardinality {
            Cardinality::OneToOne => "one_to_one",
            Cardinality::OneToMany => "one_to_many",
            Cardinality::ManyToMany => "many_to_many",
        }
        .to_string(),
        forward_label: relationship.forward_path_label.clone(),
        backward_label: relationship.backward_path_label.clone(),
        is_composite: relationship.relationship_type == RelationshipType::Composite,
    })
}

pub fn row_id_key<'a>(scan: &Scan, table: &'a Table) -> Option<&'a str> {
    let row_id = table.definition.object_id_field.as_deref()?;
    scan.relationships
        .iter()
        .filter(|held| !is_media(held))
        .filter_map(|relationship| carried_relationship(scan, relationship).ok())
        .any(|class| class.is_keyed_on(&table.name, row_id))
        .then_some(row_id)
}

fn relationship_losses(scan: &Scan, class: &NewRelationship) -> Vec<String> {
    let mut losses = vec![
        "geoplumb's relationship model has no rules, key type or notification direction, so verne cannot say whether this class carries any of them".to_string(),
    ];
    if class.is_composite {
        losses.push(COMPOSITE_LOSS.to_string());
    }
    for table in scan.user_tables() {
        let generated = [
            &table.definition.object_id_field,
            &table.definition.global_id_field,
        ];
        losses.extend(
            generated
                .into_iter()
                .flatten()
                .filter(|field| class.is_keyed_on(&table.name, field))
                .map(|field| generated_key_loss(&table.name, field)),
        );
    }
    losses
}

fn system_tables(scan: &Scan, items: &mut Vec<Item>) {
    let system: Vec<&str> = scan
        .tables
        .iter()
        .filter(|table| table.role == TableRole::System)
        .map(|table| table.name.as_str())
        .collect();
    if system.is_empty() {
        return;
    }
    items.push(Item::new(
        "geodatabase root",
        ItemKind::Metadata,
        format!(
            "{} system table{}: {}",
            system.len(),
            plural(system.len()),
            system.join(", ")
        ),
        Verdict::unsupported(
            "the geodatabase's own catalogue of items, relationships and spatial references; it describes the container rather than the data, and GeoLang keeps its own catalogue",
        ),
    ));
}

#[cfg(test)]
mod tests {
    use geoplumb::elements::{
        Cardinality, CodedValue, DomainFieldType, DomainKind, FieldDomain, MergePolicy, RangeBound,
        RangeDateTime, RelatedTableType, Relationship, RelationshipType, SplitPolicy,
    };
    use verne_core::NewRelationshipMapping;

    use super::{carried_domain, carried_relationship, domain_detail, row_id_key};
    use crate::definition::Definition;
    use crate::scan::{Field, Scan, Table, TableRole};

    fn table(name: &str, fields: &[&str]) -> Table {
        Table {
            name: name.into(),
            role: TableRole::User,
            geometry: None,
            srid: None,
            crs: None,
            features: 0,
            catalog_id: None,
            fields: fields
                .iter()
                .map(|field| Field {
                    name: (*field).into(),
                    alias: None,
                    kind: "Integer".into(),
                    domain: None,
                    not_null: false,
                })
                .collect(),
            definition: Definition {
                object_id_field: Some("OBJECTID".into()),
                ..Definition::default()
            },
            metadata: false,
        }
    }

    fn attributed_one_to_many() -> Relationship {
        Relationship {
            name: "pads_wells".into(),
            left_table_name: "pads".into(),
            right_table_name: "wells".into(),
            mapping_table_name: None,
            left_table_fields: vec!["objectid".into()],
            right_table_fields: vec!["pad_ref".into(), "well_no".into()],
            left_mapping_table_fields: Vec::new(),
            right_mapping_table_fields: vec!["well_ref".into()],
            cardinality: Cardinality::OneToMany,
            relationship_type: RelationshipType::Association,
            related_table_type: RelatedTableType::Features,
            forward_path_label: String::new(),
            backward_path_label: String::new(),
        }
    }

    #[test]
    fn an_attributed_one_to_many_class_relates_through_its_own_table() {
        let mut scan = Scan {
            tables: vec![
                table("pads", &["name"]),
                table("wells", &["well_no"]),
                table("pads_wells", &["pad_ref", "well_ref"]),
            ],
            relationships: vec![attributed_one_to_many()],
            ..Scan::default()
        };
        let class = carried_relationship(&scan, &scan.relationships[0]).unwrap();
        assert_eq!(class.origin_primary_key, "OBJECTID");
        assert_eq!(class.origin_foreign_key, "pad_ref");
        assert_eq!(
            class.mapping,
            Some(NewRelationshipMapping {
                dataset: "pads_wells".into(),
                destination_primary_key: "well_no".into(),
                destination_foreign_key: "well_ref".into(),
            })
        );
        assert_eq!(row_id_key(&scan, &scan.tables[0]), Some("OBJECTID"));
        assert_eq!(row_id_key(&scan, &scan.tables[1]), None);

        let mapping_table = scan.tables.pop().unwrap();
        let refused = carried_relationship(&scan, &scan.relationships[0]).unwrap_err();
        assert!(refused.contains("pads_wells is not one of"), "{refused}");
        assert_eq!(row_id_key(&scan, &scan.tables[0]), None);

        scan.tables.push(mapping_table);
        scan.relationships[0].left_table_fields = vec!["pad_no".into()];
        let refused = carried_relationship(&scan, &scan.relationships[0]).unwrap_err();
        assert!(refused.contains("keyed on pads.pad_no"), "{refused}");
    }

    fn domain(kind: DomainKind) -> FieldDomain {
        FieldDomain {
            name: "Area Event Type".to_string(),
            description: String::new(),
            field_type: DomainFieldType::Int32,
            kind,
            split_policy: SplitPolicy::DefaultValue,
            merge_policy: MergePolicy::DefaultValue,
        }
    }

    /// A real geodatabase holds coded domains with nothing in them, and the
    /// report has to say that rather than trail off after "coded:".
    #[test]
    fn a_coded_domain_with_no_values_says_so() {
        let detail = domain_detail(&domain(DomainKind::Coded(Vec::new())), &[]);

        assert!(detail.contains("coded, no values"), "{detail}");
        assert!(!detail.ends_with("coded: "), "{detail}");
    }

    #[test]
    fn a_coded_domain_still_lists_the_values_it_has() {
        let values = vec![CodedValue {
            code: "53700".to_string(),
            label: "Area of Complex Channels".to_string(),
        }];
        let detail = domain_detail(&domain(DomainKind::Coded(values)), &[]);

        assert!(
            detail.contains("coded: 53700=Area of Complex Channels"),
            "{detail}"
        );
    }

    #[test]
    fn a_code_of_an_integer_domain_is_a_json_number() {
        let coded = |code: &str| {
            carried_domain(&domain(DomainKind::Coded(vec![CodedValue {
                code: code.to_string(),
                label: "Channel".to_string(),
            }])))
        };
        let carried = coded("53700").expect("ptolemy takes it");
        assert_eq!(
            carried.coded_values,
            Some(serde_json::json!([{ "code": 53700, "name": "Channel" }]))
        );
        assert!(coded("53700.5").expect_err("refused").contains("53700.5"));
    }

    #[test]
    fn a_date_range_domain_carries_both_dates() {
        let bound = |year| {
            RangeBound::DateTime(RangeDateTime {
                year,
                month: 1,
                day: 2,
                hour: 3,
                minute: 4,
                second: 5.0,
                time_zone: 0,
            })
        };
        let carried = carried_domain(&FieldDomain {
            field_type: DomainFieldType::DateTime,
            ..domain(DomainKind::Range {
                minimum: bound(1990),
                maximum: bound(2030),
            })
        })
        .expect("ptolemy takes it");
        assert_eq!(carried.field_type, "date");
        assert_eq!(
            carried.range_min_date.as_deref(),
            Some("1990-01-02T03:04:05Z")
        );
        assert_eq!(
            carried.range_max_date.as_deref(),
            Some("2030-01-02T03:04:05Z")
        );
    }
}
