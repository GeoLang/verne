//! Turning a fetched service into verdicts. Every judgement about what
//! GeoLang can hold is in this file, so it can be argued with in one place.
//! The claims about ptolemy's API mirror the gdb adapter's, which were checked
//! against the real routes; what differs here is only what the REST resources
//! expose and withhold.

use verne_core::{
    COMPOSITE_LOSS, ClassRead, Item, ItemKind, JudgedAttributeRule, Losses, NewDomain,
    NewRelationship, NewRelationshipMapping, Target, Verdict, generated_key_loss,
    judge_attribute_rule, ptolemy_domain,
};

use crate::MAP_SERVICE;
use crate::service::{
    Domain, DomainKind, Field, Layer, RelationshipEnd, Service, attribute_rule, text,
};

/// Where anything that belongs to the service rather than to one layer is
/// reported.
pub const ROOT: &str = "service root";

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn plural_u64(count: u64) -> &'static str {
    if count == 1 { "" } else { "s" }
}

pub fn items(service: &Service) -> Vec<Item> {
    let mut items = Vec::new();
    for layer in service.layers.iter().filter(|layer| !layer.topology_member) {
        // a map service's tree holds layers that are not feature tables, and
        // each gets the one row that says what it is
        match layer.kind.as_deref() {
            Some("Group Layer") => {
                items.push(group_item(layer));
                continue;
            }
            Some("Raster Layer") => {
                items.push(raster_item(layer));
                continue;
            }
            Some("Topology Layer") => {
                items.push(topology_item(service, layer));
                continue;
            }
            Some("Annotation Layer") | Some("Dimension Layer") => {
                items.push(graphics_item(layer));
            }
            _ => {}
        }
        items.push(layer_item(layer));
        if let Some(item) = subtype_item(layer) {
            items.push(item);
        }
        items.extend(domain_items(layer));
        items.extend(
            attribute_rules(service, layer)
                .into_iter()
                .map(|judged| judged.item),
        );
        if layer.has_attachments {
            items.push(attachment_item(layer));
        }
        if let Some(item) = renderer_item(layer) {
            items.push(item);
        }
        if layer.time_aware {
            items.push(time_item(layer));
        }
        if layer.has_metadata {
            items.push(metadata_item(layer));
        }
    }
    items.extend(relationship_items(service));
    items.extend(hidden_rules_item(service));
    items.push(versioning_item(service));
    if service.change_tracking {
        items.push(change_tracking_item(service));
    }
    items
}

/// Change tracking is what lets a client ask `extractChanges` what changed
/// between two generations. The capability itself is not a thing ptolemy holds,
/// so the row stays a refusal; what it says is whether a later delta can ask
/// the service what changed or has to work it out by reading everything again.
fn change_tracking_item(service: &Service) -> Item {
    Item::new(
        ROOT,
        ItemKind::Temporal,
        "change tracking",
        Verdict::unsupported(if service.change_generations {
            "the service tracks changes and publishes its generation window; a full extraction records the generations it read at beside its sidecar, and a later --since asks extractChanges for the object ids edited since and fetches only those rows. a layer the service publishes no generation for puts that run back on reading the whole service and diffing it locally, which the delta's own report says"
        } else {
            "the service tracks changes but publishes no changeTrackingInfo, so the generation window extractChanges needs could only come from registering a sync replica, which writes state on the server and is not verne's to do; the current state comes across in full"
        }),
    )
}

/// A group layer is the map's tree, and ptolemy has no container above a
/// dataset, so the grouping survives only as this row.
fn group_item(layer: &Layer) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::Hierarchy,
        format!(
            "group layer holding {} member{}: {}",
            layer.sub_layers.len(),
            plural(layer.sub_layers.len()),
            layer.sub_layers.join(", ")
        ),
        Verdict::approximated(
            Target::Ptolemy,
            Losses::one(
                "ptolemy has no container above a dataset, so each member that holds features becomes its own dataset and the grouping is not a thing that can be opened, moved or granted as a whole",
            ),
        ),
    )
}

/// A raster layer in a map service. verne does not open it, so naming it is
/// the whole of what happens.
fn raster_item(layer: &Layer) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::RasterOverlay,
        "raster layer".to_string(),
        Verdict::approximated(
            Target::Terrano,
            Losses::one(
                "terrano would hold it as a GeoTIFF, and verne does not fetch or open the raster, so it is named here and nothing is extracted; its size, bands and georeferencing are unverified",
            ),
        ),
    )
}

/// The graphics of an annotation or dimension layer. The fields and shapes
/// are reported with the layer itself; this row is about what draws them.
fn graphics_item(layer: &Layer) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::Styling,
        format!(
            "{} graphics",
            layer.kind.as_deref().unwrap_or("placed").to_lowercase()
        ),
        Verdict::unsupported(
            "the text, font, symbol and placement of an annotation or dimension layer are the service's own graphics; jung places labels itself from text and an anchor, so a per-feature graphic placed by hand has nothing to be carried into",
        ),
    )
}

// ─── Layers ─────────────────────────────────────────────────────────

/// The row for one layer or table.
pub fn layer_item(layer: &Layer) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::FeatureCollection,
        layer_detail(layer),
        Verdict::with_losses(Target::Ptolemy, layer_losses(layer)),
    )
}

/// "Polygon" out of "esriGeometryPolygon", which is how an operator would say
/// it; the raw name is one prefix away.
fn geometry_word(kind: &str) -> &str {
    kind.strip_prefix("esriGeometry").unwrap_or(kind)
}

fn layer_detail(layer: &Layer) -> String {
    let mut detail = match (&layer.geometry_type, layer.count) {
        (Some(kind), Some(count)) => format!(
            "{}, {count} feature{}",
            geometry_word(kind),
            plural_u64(count)
        ),
        (Some(kind), None) => geometry_word(kind).to_string(),
        (None, Some(count)) => format!("table, {count} row{}", plural_u64(count)),
        (None, None) => "table".to_string(),
    };
    detail.push_str(&format!(
        ", {} field{}",
        layer.fields.len(),
        plural(layer.fields.len())
    ));
    let named: Vec<String> = layer
        .fields
        .iter()
        .map(|field| match &field.domain {
            Some(domain) => format!("{} -> {}", field.name, domain.name),
            None => field.name.clone(),
        })
        .collect();
    if !named.is_empty() {
        detail.push_str(&format!(" ({})", named.join(", ")));
    }
    detail
}

fn layer_losses(layer: &Layer) -> Vec<String> {
    let mut losses = Vec::new();
    let aliased: Vec<String> = layer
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
    let retyped: Vec<String> = layer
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
    if layer.geometry_type.is_some() {
        losses.extend(reprojection_losses(layer));
    } else {
        losses.push(
            "this is a table with no geometry; ptolemy's insert takes one and its column accepts a null, but a null geometry there is how a deleted version reads, so every row is committed with an empty geometry collection in place of no geometry at all".to_string(),
        );
    }
    losses
}

/// What getting a layer's geometry into the only spatial reference ptolemy
/// stores costs it. The service does the transforming: every query asks for
/// EPSG:4326 in `outSR` and verne does no coordinate arithmetic. The
/// coordinates as stored are fetched in a second pass, paired by object id,
/// and ride on each insert, where the reference can be declared at all.
fn reprojection_losses(layer: &Layer) -> Vec<String> {
    match (layer.wkid, &layer.crs_wkt) {
        (Some(4326), _) => Vec::new(),
        (Some(code), _) if code < 33000 => vec![format!(
            "ptolemy serves geometry as EPSG:4326, so every query asks the service to answer in it and the service transforms this layer out of EPSG:{code} itself; Esri does not document which datum transformation that picks and verne cannot ask for one. the coordinates as the service stores them are fetched in a second pass and ride on each insert as EPSG:{code}, stored beside the working copy and read back exactly by feature"
        )],
        (Some(code), Some(_)) => vec![format!(
            "ptolemy serves geometry as EPSG:4326, so every query asks the service to answer in it and the service transforms this layer out of wkid {code} itself; {code} is Esri's own authority rather than an EPSG code, so the coordinates as stored are fetched in a second pass and ride on each insert with the reference's WKT definition, stored beside the working copy"
        )],
        (Some(code), None) => vec![format!(
            "ptolemy serves geometry as EPSG:4326, so every query asks the service to answer in it and the service transforms this layer out of wkid {code} itself; {code} is Esri's own authority rather than an EPSG code and the layer states no WKT for it, so the original cannot be declared to ptolemy, is not fetched, and lives on only in the service"
        )],
        (None, _) => vec![
            "the layer states no spatial reference verne can read; every query still asks for EPSG:4326 and the service's own knowledge of its source reference decides what that means, so verne cannot say what the coordinates were transformed out of".to_string(),
        ],
    }
}

// ─── Fields ─────────────────────────────────────────────────────────

/// ptolemy's name for a column's own type on a dataset schema, and what
/// calling it that drops. The same seven names the gdb adapter maps onto,
/// keyed by the REST API's `esriFieldType*` enumeration.
pub fn schema_field_type(esri: &str) -> (&'static str, Option<String>) {
    match esri {
        "esriFieldTypeString" | "esriFieldTypeGUID" | "esriFieldTypeGlobalID" => ("string", None),
        "esriFieldTypeOID"
        | "esriFieldTypeSmallInteger"
        | "esriFieldTypeInteger"
        | "esriFieldTypeBigInteger" => ("integer", None),
        "esriFieldTypeSingle" | "esriFieldTypeDouble" => ("float", None),
        "esriFieldTypeDate" => ("date", None),
        "esriFieldTypeDateOnly" | "esriFieldTypeTimeOnly" | "esriFieldTypeTimestampOffset" => (
            "string",
            Some(format!(
                "a {} column, which ptolemy's date type cannot hold as it is, so it is declared a string and only the format of the text says what it is",
                esri.strip_prefix("esriFieldType").unwrap_or(esri)
            )),
        ),
        "esriFieldTypeBlob" | "esriFieldTypeRaster" => (
            "string",
            Some(format!(
                "a {} column, and ptolemy has no field type for bytes, so the schema declares a string and no value is written into it; bytes reach ptolemy only as attachments",
                esri.strip_prefix("esriFieldType").unwrap_or(esri)
            )),
        ),
        "esriFieldTypeXML" => (
            "string",
            Some(
                "an XML column, which ptolemy has no narrower type for, so it is declared a string"
                    .to_string(),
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

/// ptolemy's name for the field type a domain applies to. A domain rides on a
/// field, so the field's own type is what answers this.
pub fn domain_field_type(esri: &str) -> (&'static str, Option<String>) {
    match esri {
        "esriFieldTypeString" => ("string", None),
        "esriFieldTypeSmallInteger" | "esriFieldTypeInteger" | "esriFieldTypeBigInteger" => {
            ("integer", None)
        }
        "esriFieldTypeSingle" | "esriFieldTypeDouble" => ("float", None),
        "esriFieldTypeDate" => ("date", None),
        other => (
            "string",
            Some(format!(
                "the domain constrains a {other} field, and ptolemy's domains constrain a string, an integer, a float or a date, so it was recorded as a string"
            )),
        ),
    }
}

/// Whether a field's values are ever read into a feature's properties. The
/// geometry column is the shape itself, and bytes have nowhere to go.
pub fn carries_values(field: &Field) -> bool {
    !matches!(
        field.kind.as_str(),
        "esriFieldTypeGeometry" | "esriFieldTypeBlob" | "esriFieldTypeRaster"
    )
}

// ─── Domains ────────────────────────────────────────────────────────

/// Every distinct domain a layer uses, through a field or a subtype
/// assignment, with the fields that use it.
pub fn layer_domains(layer: &Layer) -> Vec<(Domain, Vec<String>)> {
    let mut found: Vec<(Domain, Vec<String>)> = Vec::new();
    let mut note = |domain: &Domain, user: String| match found
        .iter_mut()
        .find(|(held, _)| held.name == domain.name)
    {
        Some((_, users)) => users.push(user),
        None => found.push((domain.clone(), vec![user])),
    };
    for field in &layer.fields {
        if let Some(domain) = &field.domain {
            note(domain, format!("{}.{}", layer.name, field.name));
        }
    }
    for subtype in &layer.subtypes {
        for (field, domain) in &subtype.domains {
            note(
                domain,
                format!("{}.{} under subtype {}", layer.name, field, subtype.name),
            );
        }
    }
    found
}

fn domain_items(layer: &Layer) -> Vec<Item> {
    layer_domains(layer)
        .into_iter()
        .map(|(domain, users)| domain_item(layer, &domain, &users))
        .collect()
}

/// The row for one domain on one layer. A hosted domain rides on the layer's
/// fields rather than on a workspace, so a domain two layers share is a row on
/// each, which is also how ptolemy will hold it.
pub fn domain_item(layer: &Layer, domain: &Domain, users: &[String]) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::AttributeSchema,
        domain_detail(domain, users),
        match carried_domain(layer, domain) {
            Ok(carried) => Verdict::with_losses(
                Target::Ptolemy,
                renamed_domain_loss(domain)
                    .into_iter()
                    .chain(domain_losses(layer, &carried))
                    .collect(),
            ),
            Err(reason) => Verdict::unsupported(format!("ptolemy refuses the domain: {reason}")),
        },
    )
}

fn domain_detail(domain: &Domain, users: &[String]) -> String {
    let mut detail = format!("Domain \"{}\"", domain.name);
    if domain.name != domain.source_name && !domain.source_name.is_empty() {
        detail.push_str(&format!(", \"{}\" in the service", domain.source_name));
    }
    match &domain.kind {
        DomainKind::Coded(values) if values.is_empty() => detail.push_str(", coded, no values"),
        DomainKind::Coded(values) => {
            let listed: Vec<String> = values
                .iter()
                .map(|(code, label)| format!("{}={label}", text(code)))
                .collect();
            detail.push_str(&format!(", coded: {}", listed.join(", ")));
        }
        DomainKind::Range { min, max } => {
            let end = |bound: &Option<f64>| match bound {
                Some(value) => value.to_string(),
                None => "open".to_string(),
            };
            detail.push_str(&format!(", range: {} to {}", end(min), end(max)));
        }
    }
    if !users.is_empty() {
        detail.push_str(&format!(", used by {}", users.join(", ")));
    }
    detail
}

fn renamed_domain_loss(domain: &Domain) -> Option<String> {
    if domain.name == domain.source_name {
        return None;
    }
    Some(match domain.source_name.as_str() {
        "" => format!(
            "the service gives this domain no name, so it is created as {}",
            domain.name
        ),
        source_name => format!(
            "the layer has another domain called {source_name} with other values, and a dataset in ptolemy has one domain of each name, so this one is created as {}",
            domain.name
        ),
    })
}

fn domain_losses(layer: &Layer, domain: &NewDomain) -> Vec<String> {
    let unbound: Vec<String> = layer
        .fields
        .iter()
        .filter(|field| {
            field
                .domain
                .as_ref()
                .is_some_and(|held| held.name == domain.name)
                && schema_field_type(&field.kind).0 != domain.field_type
        })
        .map(|field| format!("{}.{} ({})", layer.name, field.name, field.kind))
        .collect();
    if unbound.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "{} {} bound to this domain and {} declared another type in ptolemy, which binds a domain only to a field of its type, so the values there are not checked against it",
        unbound.join(" and "),
        if unbound.len() == 1 { "is" } else { "are" },
        if unbound.len() == 1 { "is" } else { "are" }
    )]
}

pub fn domain_field_kind<'a>(layer: &'a Layer, domain: &Domain) -> &'a str {
    let bound = layer.fields.iter().find(|field| {
        field
            .domain
            .as_ref()
            .is_some_and(|held| held.name == domain.name)
    });
    let assigned = || {
        let (name, _) = layer
            .subtypes
            .iter()
            .flat_map(|subtype| subtype.domains.iter())
            .find(|(_, held)| held.name == domain.name)?;
        layer.fields.iter().find(|field| field.name == *name)
    };
    bound
        .or_else(assigned)
        .map_or("esriFieldTypeString", |field| field.kind.as_str())
}

pub fn carried_domain(layer: &Layer, domain: &Domain) -> Result<NewDomain, String> {
    let (field_type, _) = domain_field_type(domain_field_kind(layer, domain));
    let name = domain.name.clone();
    let carried = match &domain.kind {
        DomainKind::Coded(values) => NewDomain::coded(name, field_type, values.iter().cloned()),
        DomainKind::Range { min, max } if field_type == "date" => {
            let bound = |millis: &Option<f64>| millis.and_then(|millis| date_text(millis as i64));
            NewDomain::date_range(name, bound(min), bound(max))
        }
        DomainKind::Range { min, max } => NewDomain::range(name, field_type, *min, *max),
    };
    ptolemy_domain(&carried)?;
    Ok(carried)
}

pub fn date_text(millis: i64) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

// ─── Subtypes ───────────────────────────────────────────────────────

/// The one subtype row for a layer, absent when it has none.
pub fn subtype_item(layer: &Layer) -> Option<Item> {
    if layer.subtypes.is_empty() {
        return None;
    }
    let field = layer.subtype_field.as_ref()?;
    let listed: Vec<String> = layer
        .subtypes
        .iter()
        .map(|subtype| format!("{} {}", text(&subtype.code), subtype.name))
        .collect();
    let mut detail = format!(
        "{} subtype{} on {}.{}: {}",
        layer.subtypes.len(),
        plural(layer.subtypes.len()),
        layer.name,
        field,
        listed.join(", ")
    );
    if let Some(default) = &layer.default_subtype_code {
        detail.push_str(&format!(", default {}", text(default)));
    }

    let mut losses = Vec::new();
    let assigned: Vec<String> = layer
        .subtypes
        .iter()
        .flat_map(|subtype| subtype.domains.iter())
        .map(|(_, domain)| domain.name.clone())
        .collect();
    if !assigned.is_empty() {
        losses.push(format!(
            "the per-subtype domain assignments name domains ({}), and ptolemy's domain_assignments holds the id of a domain row, so the domains have to be loaded first and their names swapped for ids",
            dedup(assigned).join(", ")
        ));
    }
    Some(Item::new(
        layer.name.clone(),
        ItemKind::AttributeSchema,
        detail,
        Verdict::with_losses(Target::Ptolemy, losses),
    ))
}

fn dedup(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values.dedup();
    values
}

// ─── Attribute and topology rules ───────────────────────────────────

pub fn attribute_rules(service: &Service, layer: &Layer) -> Vec<JudgedAttributeRule> {
    let relationships: Vec<NewRelationship> = pairings(service)
        .iter()
        .filter_map(|pairing| carried_relationship(pairing, &|layer| layer.name.clone()).ok())
        .collect();
    layer
        .attribute_rules
        .iter()
        .map(|raw| {
            let name = raw
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unnamed");
            judge_attribute_rule(
                &layer.name,
                name,
                attribute_rule(raw),
                &relationships,
                |class| {
                    let mut classes = service.layers.iter().filter(|held| held.queryable());
                    let by_id = classes.clone().find(|held| {
                        held.catalog_id
                            .as_deref()
                            .is_some_and(|id| id.eq_ignore_ascii_case(class))
                    });
                    let read = by_id.or_else(|| classes.find(|held| held.name == class))?;
                    Some(match read.id == layer.id {
                        true => ClassRead::OwnClass,
                        false => ClassRead::OtherClass(read.name.clone()),
                    })
                },
            )
        })
        .collect()
}

fn topology_item(service: &Service, topology: &Layer) -> Item {
    let members: Vec<&str> = service
        .layers
        .iter()
        .filter(|layer| topology.sub_layer_ids.contains(&layer.id))
        .map(|layer| layer.name.as_str())
        .collect();
    let mut detail = "topology layer".to_string();
    if !members.is_empty() {
        detail.push_str(&format!(
            " with the error layer{} {}",
            plural(members.len()),
            members.join(", ")
        ));
    }
    Item::new(
        topology.name.clone(),
        ItemKind::DataModel,
        detail,
        Verdict::unsupported(
            "the REST API documents no resource that lists a topology's rules, so verne can name the topology and not say which rules it has; extracting the file geodatabase behind the service carries them",
        ),
    )
}

fn hidden_rules_item(service: &Service) -> Option<Item> {
    if service.format == MAP_SERVICE {
        return Some(Item::new(
            ROOT,
            ItemKind::DataModel,
            "attribute rules and topology rules",
            Verdict::unsupported(
                "a map service exposes neither attribute rules nor topology rules, so whether the data has any is unknown; its feature service or the geodatabase behind it can show them",
            ),
        ));
    }
    if service.supports_query_data_elements {
        return None;
    }
    Some(Item::new(
        ROOT,
        ItemKind::AttributeSchema,
        "attribute rules",
        Verdict::unsupported(
            "the service does not support queryDataElements, the only resource that lists attribute rules, so whether the data has any is unknown",
        ),
    ))
}

// ─── Relationships ──────────────────────────────────────────────────

/// A relationship as both of its ends tell it: the origin layer's entry and
/// the destination layer's, paired by id.
pub struct Pairing<'a> {
    pub origin_layer: &'a Layer,
    pub origin: &'a RelationshipEnd,
    /// Absent when the related table is not among the layers verne was
    /// pointed at: a table outside the service, which the REST model allows,
    /// or outside the one layer the operator's URL scoped verne to. ptolemy
    /// can hold neither.
    pub destination: Option<(&'a Layer, &'a RelationshipEnd)>,
    pub mapping_table: Option<&'a Layer>,
}

/// Every relationship in the service, told once from its origin end.
pub fn pairings(service: &Service) -> Vec<Pairing<'_>> {
    let mut found = Vec::new();
    for layer in &service.layers {
        for end in &layer.relationships {
            if end.role != "esriRelRoleOrigin" {
                continue;
            }
            let destination = service.layer(end.related_table_id).and_then(|related| {
                related
                    .relationships
                    .iter()
                    .find(|held| held.id == end.id && held.role == "esriRelRoleDestination")
                    .map(|held| (related, held))
            });
            found.push(Pairing {
                origin_layer: layer,
                origin: end,
                destination,
                mapping_table: end
                    .relationship_table_id
                    .and_then(|id| service.layer(id))
                    .filter(|layer| layer.queryable()),
            });
        }
    }
    found
}

fn relationship_items(service: &Service) -> Vec<Item> {
    pairings(service)
        .iter()
        .map(|pairing| relationship_item(pairing))
        .collect()
}

/// The row for one relationship.
pub fn relationship_item(pairing: &Pairing<'_>) -> Item {
    Item::new(
        ROOT,
        ItemKind::Relationship,
        relationship_detail(pairing),
        match carried_relationship(pairing, &|layer| layer.name.clone()) {
            Ok(class) => {
                Verdict::with_losses(Target::Ptolemy, relationship_losses(pairing, &class))
            }
            Err(reason) => Verdict::unsupported(reason),
        },
    )
}

/// "one to many" out of "esriRelCardinalityOneToMany".
fn cardinality_words(esri: &str) -> &'static str {
    match esri {
        "esriRelCardinalityOneToOne" => "one to one",
        "esriRelCardinalityOneToMany" => "one to many",
        "esriRelCardinalityManyToMany" => "many to many",
        _ => "unstated cardinality",
    }
}

fn relationship_detail(pairing: &Pairing<'_>) -> String {
    let origin = pairing.origin;
    let side = |layer: &Layer, key: &Option<String>| match key {
        Some(field) => format!("{}.{}", layer.name, field),
        None => layer.name.clone(),
    };
    let destination = match &pairing.destination {
        Some((layer, end)) => side(layer, &end.key_field),
        None => format!(
            "table id {}, not among the layers verne was pointed at",
            origin.related_table_id
        ),
    };
    let mut detail = format!(
        "{}: {} -> {}, {}, {}",
        origin.name,
        side(pairing.origin_layer, &origin.key_field),
        destination,
        cardinality_words(&origin.cardinality),
        if origin.composite {
            "composite"
        } else {
            "simple"
        },
    );
    if origin.relationship_table_id.is_some() {
        detail.push_str(", through a mapping table");
    }
    detail
}

fn key_field(layer: &Layer, key: &Option<String>) -> Result<String, String> {
    if !layer.queryable() {
        return Err(format!("{} is not a layer verne loads", layer.name));
    }
    let key = key
        .as_deref()
        .ok_or_else(|| format!("the service names no key field of {}", layer.name))?;
    layer
        .fields
        .iter()
        .filter(|field| carries_values(field))
        .find(|field| field.name.eq_ignore_ascii_case(key))
        .map(|field| field.name.clone())
        .ok_or_else(|| {
            format!(
                "the class is keyed on {}.{key}, which is not a field verne loads",
                layer.name
            )
        })
}

pub fn carried_relationship(
    pairing: &Pairing<'_>,
    dataset_name: &dyn Fn(&Layer) -> String,
) -> Result<NewRelationship, String> {
    let origin = pairing.origin;
    let Some((destination_layer, destination)) = pairing.destination else {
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
    let origin_primary_key = key_field(pairing.origin_layer, &origin.key_field)?;
    let destination_key = key_field(destination_layer, &destination.key_field)?;
    let (origin_foreign_key, mapping) = match (pairing.mapping_table, origin.relationship_table_id)
    {
        (Some(table), _) => (
            key_field(table, &origin.key_field_in_relationship_table)?,
            Some(NewRelationshipMapping {
                dataset: dataset_name(table),
                destination_primary_key: destination_key,
                destination_foreign_key: key_field(
                    table,
                    &destination.key_field_in_relationship_table,
                )?,
            }),
        ),
        (None, Some(id)) => {
            return Err(format!(
                "the pairs are in the mapping table, table id {id}, which is not among the layers verne was pointed at, so its pairs are lost"
            ));
        }
        (None, None) if cardinality == "many_to_many" => {
            return Err(
                "the pairs are in a mapping table the service does not name, so its pairs are lost"
                    .into(),
            );
        }
        (None, None) => (destination_key, None),
    };
    Ok(NewRelationship {
        name: origin.name.clone(),
        origin_dataset: dataset_name(pairing.origin_layer),
        destination_dataset: dataset_name(destination_layer),
        origin_primary_key,
        origin_foreign_key,
        mapping,
        cardinality: cardinality.to_string(),
        // the REST layer description carries no labels, and the report says so
        forward_label: String::new(),
        backward_label: String::new(),
        is_composite: origin.composite,
    })
}

fn relationship_losses(pairing: &Pairing<'_>, class: &NewRelationship) -> Vec<String> {
    let mut losses = vec![
        "the layer's relationship description carries no forward or backward label and no rules, so ptolemy's labels are created empty and verne cannot say whether the class carries rules at all".to_string(),
    ];
    if class.is_composite {
        losses.push(COMPOSITE_LOSS.to_string());
    }
    let mut layers = vec![pairing.origin_layer];
    layers.extend(pairing.destination.map(|(layer, _)| layer));
    layers.extend(pairing.mapping_table);
    // an origin related to itself is one layer
    layers.dedup_by_key(|layer| layer.id);
    for layer in layers {
        losses.extend(
            [&layer.object_id_field, &layer.global_id_field]
                .into_iter()
                .flatten()
                .filter(|field| class.is_keyed_on(&layer.name, field))
                .map(|field| generated_key_loss(&layer.name, field)),
        );
    }
    losses
}

// ─── Attachments ────────────────────────────────────────────────────

/// The row for one layer's attachments.
pub fn attachment_item(layer: &Layer) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::EmbeddedResource,
        format!("attachments on {}", layer.name),
        Verdict::with_losses(
            Target::Ptolemy,
            vec![
                "an attachment in ptolemy hangs off a feature on one branch, so it reaches the branch the load created and a second branch of the same dataset shows the feature without it".to_string(),
                "ptolemy takes the bytes as base64 inside a JSON request body of at most 32 MB, so a file over about 24 MB is not stored, and the load prints its name and continues".to_string(),
                "the service's attachment record can carry keywords and camera EXIF beside the bytes; ptolemy's attachment has no field for either, so they are written into its free-form metadata JSON, which nothing in the platform reads".to_string(),
            ],
        ),
    )
}

// ─── The rest of the layer ──────────────────────────────────────────

/// How the layer is drawn. The whole `drawingInfo` reaches ptolemy verbatim as
/// one style document, symbols, class breaks and label classes and all, so
/// nothing about it is left on the service. What no part of the platform does
/// yet is read it: it is stored and served back as the Esri document it is.
pub fn renderer_item(layer: &Layer) -> Option<Item> {
    layer.drawing_info.as_ref()?;
    let detail = match layer.renderer.as_deref() {
        Some(kind) => format!("{kind} renderer"),
        None => "drawing info with no renderer".to_string(),
    };
    Some(Item::new(
        layer.name.clone(),
        ItemKind::Styling,
        detail,
        Verdict::approximated(
            Target::Ptolemy,
            Losses::one(
                "the layer's whole drawingInfo is carried verbatim as one symbology rule, tagged with the format it is in, and nothing in the platform reads that format yet: ptolemy stores it and serves it back, so what draws with it is whatever client knows Esri's symbols",
            ),
        ),
    ))
}

fn time_item(layer: &Layer) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::Temporal,
        "time-aware layer".to_string(),
        Verdict::unsupported(
            "the layer declares time settings over its fields; verne carries those fields as ordinary columns and does not map the settings onto anything, so the dataset ptolemy gets is not time-aware",
        ),
    )
}

fn metadata_item(layer: &Layer) -> Item {
    Item::new(
        layer.name.clone(),
        ItemKind::Metadata,
        "metadata record".to_string(),
        Verdict::unsupported(
            "the record is not read: verne writes no dataset metadata, so ptolemy's description, source, licence, attribution and keywords stay empty and the record's lineage, contacts, extents, dates and the standard it follows are not carried either",
        ),
    )
}

/// Versioning is a fact about the geodatabase behind the service. A hosted
/// layer has none; an enterprise service can, and verne reads only the
/// version the service answers with. A FeatureServer says it once at the
/// root, a MapServer says it per layer, and either way the answer is the
/// same: the current version comes across and the tree does not.
fn versioning_item(service: &Service) -> Item {
    let versioned: Vec<&str> = service
        .layers
        .iter()
        .filter(|layer| layer.versioned)
        .map(|layer| layer.name.as_str())
        .collect();
    let verdict = if service.versioned || !versioned.is_empty() {
        Verdict::unsupported(match &service.gdb_version {
            Some(version) => format!(
                "the service fronts versioned data and every query here asked for version {version}, so that one version's state comes across per extraction; the tree itself, its edits and its conflicts are not read, so nothing here reaches geogit's branches"
            ),
            None => "the service fronts versioned data and verne queries only the default version it answers with; a named version can be read with --gdb-version, one per extraction, but the version tree, its edits and its conflicts are not read, so nothing here reaches geogit's branches".to_string(),
        })
    } else {
        Verdict::not_applicable(
            "the service reports no versioned data, so there is no version tree to carry",
        )
    };
    let detail = if versioned.is_empty() {
        "versioning and archiving".to_string()
    } else {
        format!(
            "versioning and archiving, versioned data behind {}",
            versioned.join(", ")
        )
    };
    Item::new(ROOT, ItemKind::Temporal, detail, verdict)
}
