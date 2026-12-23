//! What a feature service says about itself, read once and kept.
//!
//! The raw structs mirror the JSON the REST API documents and stay private;
//! the public model is what the verdicts and the extraction reason over. Esri's
//! docs leave a few shapes loose, so the parsing is deliberately forgiving
//! where they are: a range domain's bounds have been seen as `range: [min,
//! max]` and as `min`/`max`, and a coded value's code is a number on an
//! integer domain and a string on a string one.

use serde::Deserialize;
use verne_core::EsriAttributeRule;

use crate::changes::LayerGen;

/// A feature or map service, its layers and tables already fetched.
#[derive(Debug)]
pub struct Service {
    /// The FeatureServer or MapServer root, no trailing slash.
    pub url: String,
    /// What an operator would call the service: "ArcGIS Feature Service" or
    /// "ArcGIS Map Service", decided by the root the URL named.
    pub format: &'static str,
    /// The one layer the operator's URL scoped verne to, when it named one.
    /// `layers` then holds it and nothing else.
    pub scope: Option<i64>,
    /// The geodatabase version every query is asked against, when the
    /// operator named one. Absent means the default version, which is the
    /// only one a service will name unprompted: there is no REST resource
    /// here that lists versions, so knowing the name is the operator's part.
    pub gdb_version: Option<String>,
    pub description: Option<String>,
    /// `hasVersionedData`: only an enterprise geodatabase behind the service
    /// can make this true.
    pub versioned: bool,
    /// Whether the service's capabilities include ChangeTracking, which is
    /// what would let a client ask `extractChanges` what changed between two
    /// generations.
    pub change_tracking: bool,
    /// Whether the service publishes `changeTrackingInfo`, the generation
    /// window `extractChanges` needs. A service can track changes and still
    /// keep this null, and then only a sync replica could obtain generations,
    /// which registers state on the server and is not verne's to do.
    pub change_generations: bool,
    /// The generations `changeTrackingInfo.layerServerGens` publishes, which
    /// is the cursor a later delta sends back. Empty where the service
    /// publishes none, and then a delta has nothing to ask about.
    pub layer_server_gens: Vec<LayerGen>,
    pub supports_query_data_elements: bool,
    pub topology_layer_ids: Vec<i64>,
    pub layers: Vec<Layer>,
}

impl Service {
    pub fn layer(&self, id: i64) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }
}

impl Layer {
    /// Whether the layer holds rows verne can query for. A group layer is
    /// structure and a raster layer is a picture: neither answers `/query`
    /// with features.
    pub fn queryable(&self) -> bool {
        !self.topology_member
            && !matches!(
                self.kind.as_deref(),
                Some("Group Layer") | Some("Raster Layer") | Some("Topology Layer")
            )
    }
}

/// One layer or table of the service, from `{root}/{id}?f=json`.
#[derive(Debug)]
pub struct Layer {
    pub id: i64,
    pub name: String,
    /// The layer's `type`: `Feature Layer`, `Table`, `Group Layer`, `Raster
    /// Layer` and so on. A FeatureServer usually omits it on tables; a
    /// MapServer states it on everything, and it is what says a layer has no
    /// features to ask for.
    pub kind: Option<String>,
    /// The group layer this one sits under, and the members when this is
    /// itself a group: a MapServer's layer tree, flat on a FeatureServer.
    pub parent_layer: Option<String>,
    pub sub_layers: Vec<String>,
    pub sub_layer_ids: Vec<i64>,
    // an error or dirty area layer listed in a topology layer's subLayerIds
    pub topology_member: bool,
    /// `isDataVersioned`: the data behind the layer is versioned in the
    /// enterprise geodatabase serving it.
    pub versioned: bool,
    /// `esriGeometry*`, absent on a table.
    pub geometry_type: Option<String>,
    pub has_z: bool,
    pub has_m: bool,
    /// The reference the layer answers in when no `outSR` is asked for:
    /// `latestWkid` where the service states one, else `wkid`.
    pub wkid: Option<i32>,
    /// The same reference as WKT, which is how a custom or compound one is
    /// stated when no code names it.
    pub crs_wkt: Option<String>,
    pub object_id_field: Option<String>,
    /// The column holding the service's own row id, a GUID in braces. What a
    /// change file names a feature by when it is talking about the attachments
    /// hanging off it, so a layer without one cannot have its attachment edits
    /// paired with anything.
    pub global_id_field: Option<String>,
    pub max_record_count: Option<u64>,
    pub supports_pagination: bool,
    pub supports_query_attachments: bool,
    pub has_attachments: bool,
    pub has_metadata: bool,
    /// The layer's whole `drawingInfo` as the service sent it: the renderer,
    /// the label classes, the transparency, and anything else in there. Kept
    /// verbatim because nothing here reads it, and an Esri symbol has more in
    /// it than any model verne could write down without losing some of it.
    pub drawing_info: Option<serde_json::Value>,
    /// The renderer's `type` out of that, which is the name the report calls
    /// the drawing by.
    pub renderer: Option<String>,
    /// Whether the layer declares time awareness.
    pub time_aware: bool,
    pub fields: Vec<Field>,
    pub subtype_field: Option<String>,
    pub default_subtype_code: Option<serde_json::Value>,
    pub subtypes: Vec<Subtype>,
    pub relationships: Vec<RelationshipEnd>,
    /// Filled by a count query, not by the layer resource.
    pub count: Option<u64>,
    pub catalog_id: Option<String>,
    pub attribute_rules: Vec<serde_json::Value>,
}

#[derive(Debug)]
pub struct Field {
    pub name: String,
    /// The label the layer's users read the column by, absent when it is the
    /// name again.
    pub alias: Option<String>,
    /// `esriFieldType*`, as the service names it.
    pub kind: String,
    pub nullable: bool,
    pub domain: Option<Domain>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Domain {
    pub name: String,
    pub source_name: String,
    pub kind: DomainKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DomainKind {
    /// Code and label pairs. A code arrives as a JSON number on an integer
    /// domain and a string on a string one.
    Coded(Vec<(serde_json::Value, String)>),
    Range {
        min: Option<f64>,
        max: Option<f64>,
    },
}

#[derive(Debug)]
pub struct Subtype {
    pub code: serde_json::Value,
    pub name: String,
    pub default_values: serde_json::Map<String, serde_json::Value>,
    /// Field to the domain that applies under this subtype. An `inherited`
    /// entry means the field keeps its own domain and is not listed here.
    pub domains: Vec<(String, Domain)>,
}

/// One layer's half of a relationship. The other half is the entry with the
/// same id on the related layer, and pairing the two is the reader's job.
#[derive(Debug)]
pub struct RelationshipEnd {
    pub id: i64,
    pub name: String,
    pub related_table_id: i64,
    /// `esriRelCardinality*`.
    pub cardinality: String,
    /// `esriRelRoleOrigin` or `esriRelRoleDestination`.
    pub role: String,
    pub key_field: Option<String>,
    pub composite: bool,
    /// The mapping table of an attributed or many-to-many class.
    pub relationship_table_id: Option<i64>,
    pub key_field_in_relationship_table: Option<String>,
}

// ─── Raw JSON ───────────────────────────────────────────────────────

/// The API writes `"fields": null` where it means none: a group layer's field
/// list is an explicit null, not an absent key, and serde's `default` only
/// covers absence.
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawService {
    #[serde(default)]
    service_description: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    has_versioned_data: bool,
    #[serde(default)]
    capabilities: String,
    #[serde(default)]
    change_tracking_info: Option<serde_json::Value>,
    #[serde(default)]
    supports_query_data_elements: bool,
    #[serde(default)]
    controller_dataset_layers: Option<RawControllerDatasetLayers>,
    #[serde(default)]
    layers: Vec<RawListed>,
    #[serde(default)]
    tables: Vec<RawListed>,
}

#[derive(Deserialize)]
struct RawListed {
    id: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawControllerDatasetLayers {
    #[serde(default, deserialize_with = "null_default")]
    topology_layer_ids: Vec<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLayer {
    id: i64,
    name: String,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    parent_layer: Option<RawNamed>,
    #[serde(default, deserialize_with = "null_default")]
    sub_layers: Vec<RawNamed>,
    #[serde(default, deserialize_with = "null_default")]
    sub_layer_ids: Vec<i64>,
    #[serde(default)]
    is_data_versioned: bool,
    #[serde(default)]
    geometry_type: Option<String>,
    #[serde(default)]
    has_z: bool,
    #[serde(default)]
    has_m: bool,
    #[serde(default)]
    extent: Option<RawExtent>,
    #[serde(default)]
    object_id_field: Option<String>,
    #[serde(default)]
    global_id_field: Option<String>,
    #[serde(default)]
    max_record_count: Option<u64>,
    #[serde(default)]
    advanced_query_capabilities: Option<RawQueryCapabilities>,
    #[serde(default)]
    has_attachments: bool,
    #[serde(default)]
    has_metadata: bool,
    /// Read as raw JSON rather than into a struct: it is carried verbatim, and
    /// a struct would be a claim about which parts of an Esri symbol matter.
    #[serde(default)]
    drawing_info: Option<serde_json::Value>,
    #[serde(default)]
    time_info: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "null_default")]
    fields: Vec<RawField>,
    #[serde(default)]
    subtype_field: Option<String>,
    #[serde(default)]
    default_subtype_code: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "null_default")]
    subtypes: Vec<RawSubtype>,
    #[serde(default, deserialize_with = "null_default")]
    relationships: Vec<RawRelationship>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawExtent {
    #[serde(default)]
    spatial_reference: Option<RawSpatialReference>,
}

/// A `{id, name}` pair, which is how a layer names its parent and members.
#[derive(Deserialize)]
struct RawNamed {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSpatialReference {
    #[serde(default)]
    wkid: Option<i32>,
    #[serde(default)]
    latest_wkid: Option<i32>,
    #[serde(default)]
    wkt: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueryCapabilities {
    #[serde(default)]
    supports_pagination: bool,
    #[serde(default)]
    supports_query_attachments: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawField {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    alias: Option<String>,
    #[serde(default = "nullable_default")]
    nullable: bool,
    #[serde(default)]
    domain: Option<RawDomain>,
}

/// A field that says nothing about nullability is taken as nullable: the
/// safer schema is the one that demands less.
fn nullable_default() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDomain {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    coded_values: Vec<RawCodedValue>,
    /// The documented shape is `range: [min, max]`; `min`/`max` have been
    /// seen in renderings of the same page, so both are read.
    #[serde(default, deserialize_with = "null_default")]
    range: Vec<serde_json::Value>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
}

#[derive(Deserialize)]
struct RawCodedValue {
    #[serde(default)]
    name: Option<String>,
    code: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSubtype {
    code: serde_json::Value,
    name: String,
    #[serde(default, deserialize_with = "null_default")]
    default_values: serde_json::Map<String, serde_json::Value>,
    #[serde(default, deserialize_with = "null_default")]
    domains: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRelationship {
    id: i64,
    name: String,
    related_table_id: i64,
    #[serde(default)]
    cardinality: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    key_field: Option<String>,
    #[serde(default)]
    composite: bool,
    #[serde(default)]
    relationship_table_id: Option<i64>,
    #[serde(default)]
    key_field_in_relationship_table: Option<String>,
}

// ─── Parsing ────────────────────────────────────────────────────────

/// The ids the service lists, layers first, tables after, service order kept.
pub fn parse_service(json: &serde_json::Value) -> Result<(ServiceHead, Vec<i64>), String> {
    let raw: RawService =
        serde_json::from_value(json.clone()).map_err(|error| error.to_string())?;
    let ids = raw
        .layers
        .iter()
        .chain(raw.tables.iter())
        .map(|listed| listed.id)
        .collect();
    let tracking = raw
        .change_tracking_info
        .filter(|info| !info.is_null())
        // a generation whose shape verne does not know is no cursor, so an
        // unreadable list reads as none rather than failing the open
        .map(|info| {
            info.get("layerServerGens")
                .cloned()
                .and_then(|gens| serde_json::from_value::<Vec<LayerGen>>(gens).ok())
                .unwrap_or_default()
        });
    Ok((
        ServiceHead {
            description: raw
                .service_description
                .or(raw.description)
                .filter(|text| !text.trim().is_empty()),
            versioned: raw.has_versioned_data,
            change_tracking: raw
                .capabilities
                .split(',')
                .any(|held| held.trim() == "ChangeTracking"),
            change_generations: tracking.is_some(),
            layer_server_gens: tracking.unwrap_or_default(),
            supports_query_data_elements: raw.supports_query_data_elements,
            topology_layer_ids: raw
                .controller_dataset_layers
                .map(|layers| layers.topology_layer_ids)
                .unwrap_or_default(),
        },
        ids,
    ))
}

/// The service-level facts, before any layer is fetched.
pub struct ServiceHead {
    pub description: Option<String>,
    pub versioned: bool,
    pub change_tracking: bool,
    pub change_generations: bool,
    pub layer_server_gens: Vec<LayerGen>,
    pub supports_query_data_elements: bool,
    pub topology_layer_ids: Vec<i64>,
}

fn name_domains_apart(fields: &mut [Field], subtypes: &mut [Subtype]) {
    let bound = fields
        .iter_mut()
        .filter_map(|field| Some((field.name.as_str(), field.domain.as_mut()?)));
    let assigned = subtypes
        .iter_mut()
        .flat_map(|subtype| subtype.domains.iter_mut())
        .map(|(field, domain)| (field.as_str(), domain));
    let domains: Vec<(&str, &mut Domain)> = bound.chain(assigned).collect();
    let source_names: Vec<String> = domains
        .iter()
        .map(|(_, domain)| domain.source_name.clone())
        .collect();
    let mut named: Vec<(Domain, String)> = Vec::new();
    for (field, domain) in domains {
        if let Some((_, name)) = named.iter().find(|(held, _)| held == domain) {
            domain.name = name.clone();
            continue;
        }
        let taken = |name: &String| named.iter().any(|(_, held)| held == name);
        let source_name = &domain.source_name;
        let name = if source_name.is_empty() || taken(source_name) {
            let base = match source_name.as_str() {
                "" => field,
                source_name => source_name,
            };
            std::iter::once(base.to_string())
                .chain((2..).map(|number| format!("{base} {number}")))
                .find(|name| !source_names.contains(name) && !taken(name))
                .expect("the numbers do not run out")
        } else {
            source_name.clone()
        };
        named.push((domain.clone(), name.clone()));
        domain.name = name;
    }
}

pub fn parse_layer(json: &serde_json::Value) -> Result<Layer, String> {
    let raw: RawLayer = serde_json::from_value(json.clone()).map_err(|error| error.to_string())?;
    let capabilities = raw
        .advanced_query_capabilities
        .unwrap_or(RawQueryCapabilities {
            supports_pagination: false,
            supports_query_attachments: false,
        });
    let reference = raw.extent.and_then(|extent| extent.spatial_reference);
    // a MapServer layer often leaves objectIdField empty and declares the
    // object id only as a field, so the field is the fallback
    let object_id_field = raw
        .object_id_field
        .filter(|name| !name.is_empty())
        .or_else(|| {
            raw.fields
                .iter()
                .find(|field| field.kind == "esriFieldTypeOID")
                .map(|field| field.name.clone())
        });
    // stated as a field on layers that leave globalIdField out, the same way
    // an object id is
    let global_id_field = raw
        .global_id_field
        .filter(|name| !name.is_empty())
        .or_else(|| {
            raw.fields
                .iter()
                .find(|field| field.kind == "esriFieldTypeGlobalID")
                .map(|field| field.name.clone())
        });
    // an explicit null is how the API writes "none" here as well
    let drawing_info = raw.drawing_info.filter(|info| !info.is_null());
    let mut fields: Vec<Field> = raw.fields.into_iter().map(field).collect();
    let mut subtypes: Vec<Subtype> = raw.subtypes.into_iter().map(subtype).collect();
    name_domains_apart(&mut fields, &mut subtypes);
    Ok(Layer {
        id: raw.id,
        kind: raw.kind.filter(|kind| !kind.is_empty()),
        parent_layer: raw.parent_layer.and_then(|held| held.name),
        sub_layers: raw
            .sub_layers
            .into_iter()
            .filter_map(|held| held.name)
            .collect(),
        sub_layer_ids: raw.sub_layer_ids,
        topology_member: false,
        versioned: raw.is_data_versioned,
        geometry_type: raw.geometry_type.filter(|kind| kind != "esriGeometryNull"),
        has_z: raw.has_z,
        has_m: raw.has_m,
        wkid: reference
            .as_ref()
            .and_then(|held| held.latest_wkid.or(held.wkid)),
        crs_wkt: reference
            .and_then(|held| held.wkt)
            .filter(|wkt| !wkt.trim().is_empty()),
        object_id_field,
        global_id_field,
        max_record_count: raw.max_record_count,
        supports_pagination: capabilities.supports_pagination,
        supports_query_attachments: capabilities.supports_query_attachments,
        has_attachments: raw.has_attachments,
        has_metadata: raw.has_metadata,
        renderer: drawing_info
            .as_ref()
            .and_then(|info| info.get("renderer"))
            .and_then(|renderer| renderer.get("type"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        drawing_info,
        time_aware: raw.time_info.is_some_and(|info| !info.is_null()),
        fields,
        subtype_field: raw.subtype_field.filter(|name| !name.is_empty()),
        default_subtype_code: raw.default_subtype_code.filter(|code| !code.is_null()),
        subtypes,
        relationships: raw
            .relationships
            .into_iter()
            .map(|held| RelationshipEnd {
                id: held.id,
                name: held.name,
                related_table_id: held.related_table_id,
                cardinality: held.cardinality,
                role: held.role,
                key_field: held.key_field.filter(|name| !name.is_empty()),
                composite: held.composite,
                relationship_table_id: held.relationship_table_id,
                key_field_in_relationship_table: held
                    .key_field_in_relationship_table
                    .filter(|name| !name.is_empty()),
            })
            .collect(),
        count: None,
        catalog_id: None,
        attribute_rules: Vec::new(),
        name: raw.name,
    })
}

pub struct DataElement {
    pub layer_id: i64,
    pub catalog_id: Option<String>,
    pub attribute_rules: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDataElements {
    layer_data_elements: Vec<RawLayerDataElement>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLayerDataElement {
    layer_id: i64,
    data_element: RawDataElement,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDataElement {
    #[serde(default, rename = "catalogID")]
    catalog_id: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    attribute_rules: Vec<serde_json::Value>,
}

pub fn parse_data_elements(json: &serde_json::Value) -> Result<Vec<DataElement>, String> {
    let raw: RawDataElements =
        serde_json::from_value(json.clone()).map_err(|error| error.to_string())?;
    Ok(raw
        .layer_data_elements
        .into_iter()
        .map(|element| DataElement {
            layer_id: element.layer_id,
            catalog_id: element.data_element.catalog_id.filter(|id| !id.is_empty()),
            attribute_rules: element.data_element.attribute_rules,
        })
        .collect())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAttributeRule {
    name: String,
    #[serde(rename = "type")]
    rule_type: String,
    evaluation_order: i32,
    #[serde(default)]
    field_name: Option<String>,
    subtype_code: i32,
    #[serde(default, deserialize_with = "null_default")]
    subtype_codes: Vec<i32>,
    #[serde(default)]
    description: Option<String>,
    error_number: i32,
    #[serde(default)]
    error_message: Option<String>,
    user_editable: bool,
    is_enabled: bool,
    references_external_service: bool,
    exclude_from_client_evaluation: bool,
    script_expression: String,
    #[serde(default, deserialize_with = "null_default")]
    triggering_events: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    triggering_fields: Vec<String>,
    #[serde(default)]
    check_parameters: Option<RawPropertySet>,
    #[serde(default)]
    category: Option<i64>,
    severity: i32,
    #[serde(default)]
    tags: Option<String>,
    batch: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPropertySet {
    #[serde(default, deserialize_with = "null_default")]
    property_set_items: Vec<serde_json::Value>,
}

pub fn attribute_rule(json: &serde_json::Value) -> Result<EsriAttributeRule, String> {
    let raw = RawAttributeRule::deserialize(json)
        .map_err(|error| format!("verne cannot read the rule the service sent: {error}"))?;
    let stated = |text: Option<String>| text.filter(|text| !text.is_empty());
    Ok(EsriAttributeRule {
        name: raw.name,
        rule_type: raw.rule_type,
        triggering_events: raw.triggering_events,
        triggering_fields: raw.triggering_fields,
        evaluation_order: raw.evaluation_order,
        field_name: stated(raw.field_name),
        subtype_code: raw.subtype_code,
        subtype_codes: raw.subtype_codes,
        description: stated(raw.description),
        error_number: raw.error_number,
        error_message: stated(raw.error_message),
        severity: raw.severity,
        user_editable: raw.user_editable,
        is_enabled: raw.is_enabled,
        references_external_service: raw.references_external_service,
        exclude_from_client_evaluation: raw.exclude_from_client_evaluation,
        script_expression: raw.script_expression,
        has_check_parameters: raw
            .check_parameters
            .is_some_and(|set| !set.property_set_items.is_empty()),
        category: raw.category,
        tags: stated(raw.tags),
        batch: raw.batch,
    })
}

fn field(raw: RawField) -> Field {
    let alias = raw
        .alias
        .filter(|alias| !alias.is_empty() && *alias != raw.name);
    Field {
        domain: raw.domain.and_then(domain),
        name: raw.name,
        kind: raw.kind,
        alias,
        nullable: raw.nullable,
    }
}

/// A domain the sidecar can hold: coded or range. An `inherited` marker is
/// not a domain, and a kind the docs do not name is left out rather than
/// guessed at.
fn domain(raw: RawDomain) -> Option<Domain> {
    let kind = match raw.kind.as_str() {
        "codedValue" => DomainKind::Coded(
            raw.coded_values
                .into_iter()
                .map(|value| {
                    let label = value.name.unwrap_or_else(|| text(&value.code));
                    (value.code, label)
                })
                .collect(),
        ),
        "range" => {
            let bound = |index: usize| raw.range.get(index).and_then(serde_json::Value::as_f64);
            DomainKind::Range {
                min: bound(0).or(raw.min),
                max: bound(1).or(raw.max),
            }
        }
        _ => return None,
    };
    let source_name = raw.name.unwrap_or_default();
    Some(Domain {
        name: source_name.clone(),
        source_name,
        kind,
    })
}

fn subtype(raw: RawSubtype) -> Subtype {
    let domains = raw
        .domains
        .into_iter()
        .filter_map(|(field, value)| {
            let raw: RawDomain = serde_json::from_value(value).ok()?;
            Some((field, domain(raw)?))
        })
        .collect();
    Subtype {
        code: raw.code,
        name: raw.name,
        default_values: raw.default_values,
        domains,
    }
}

/// A JSON scalar as the text the sidecar writes: a string as it stands, a
/// number or bool as it prints.
pub fn text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
