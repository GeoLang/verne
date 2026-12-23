//! The Esri layer definition XML, which the reader hands back whole and does
//! not interpret. Subtypes and the annotation flag live only here.
//!
//! Element names follow Esri's geodatabase XML schema, which is what the
//! `GDB_Items.Definition` blob holds.

use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesRef, Event};
use verne_core::EsriAttributeRule;

/// One subtype: a code in the subtype field, and what that code implies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Subtype {
    pub code: String,
    pub name: String,
    /// Per-field domain and default, as `SubtypeFieldInfo` gives them.
    pub fields: Vec<SubtypeField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubtypeField {
    pub name: String,
    pub domain: Option<String>,
    pub default_value: Option<String>,
}

impl SubtypeField {
    fn is_empty(&self) -> bool {
        self.name.is_empty() && self.domain.is_none() && self.default_value.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttributeRule {
    pub name: String,
    pub rule_type: String,
    pub evaluation_order: Option<String>,
    pub field_name: Option<String>,
    pub subtype_code: Option<String>,
    pub subtype_codes: Vec<String>,
    pub description: Option<String>,
    pub error_number: Option<String>,
    pub error_message: Option<String>,
    pub user_editable: Option<String>,
    pub is_enabled: Option<String>,
    pub references_external_service: Option<String>,
    pub exclude_from_client_evaluation: Option<String>,
    pub script_expression: String,
    pub triggering_events: Vec<String>,
    pub triggering_fields: Vec<String>,
    pub has_check_parameters: bool,
    pub category: Option<String>,
    pub severity: Option<String>,
    pub tags: Option<String>,
    pub batch: Option<String>,
}

fn number<T: std::str::FromStr>(element: &str, text: &Option<String>) -> Result<T, String> {
    let text = text
        .as_deref()
        .ok_or_else(|| format!("the rule has no {element}"))?;
    text.parse()
        .map_err(|_| format!("the rule's {element} is \"{text}\", which is not a number"))
}

fn flag(element: &str, text: &Option<String>) -> Result<bool, String> {
    match text.as_deref() {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(format!(
            "the rule's {element} is \"{other}\", which is neither true nor false"
        )),
        None => Err(format!("the rule has no {element}")),
    }
}

impl AttributeRule {
    pub fn typed(&self) -> Result<EsriAttributeRule, String> {
        Ok(EsriAttributeRule {
            name: self.name.clone(),
            rule_type: self.rule_type.clone(),
            triggering_events: self.triggering_events.clone(),
            triggering_fields: self.triggering_fields.clone(),
            evaluation_order: number("EvaluationOrder", &self.evaluation_order)?,
            field_name: self.field_name.clone(),
            subtype_code: number("SubtypeCode", &self.subtype_code)?,
            subtype_codes: self
                .subtype_codes
                .iter()
                .map(|code| number("SubtypeCodes", &Some(code.clone())))
                .collect::<Result<_, _>>()?,
            description: self.description.clone(),
            error_number: number("ErrorNumber", &self.error_number)?,
            error_message: self.error_message.clone(),
            severity: number("Severity", &self.severity)?,
            user_editable: flag("UserEditable", &self.user_editable)?,
            is_enabled: flag("IsEnabled", &self.is_enabled)?,
            references_external_service: flag(
                "ReferencesExternalService",
                &self.references_external_service,
            )?,
            exclude_from_client_evaluation: flag(
                "ExcludeFromClientEvaluation",
                &self.exclude_from_client_evaluation,
            )?,
            script_expression: self.script_expression.clone(),
            has_check_parameters: self.has_check_parameters,
            category: match &self.category {
                Some(_) => Some(number("Category", &self.category)?),
                None => None,
            },
            tags: self.tags.clone(),
            batch: flag("Batch", &self.batch)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Definition {
    /// `\FeatureDataset\name`, or `\name` for a layer at the top.
    pub catalog_path: Option<String>,
    /// `esriFTSimple`, `esriFTAnnotation`, `esriFTDimension` and the rest.
    pub feature_type: Option<String>,
    pub subtype_field: Option<String>,
    pub default_subtype: Option<String>,
    pub subtypes: Vec<Subtype>,
    pub dsid: Option<String>,
    pub object_id_field: Option<String>,
    pub global_id_field: Option<String>,
    pub attribute_rules: Vec<AttributeRule>,
}

impl Definition {
    /// The feature dataset a layer sits in, from its catalog path.
    pub fn feature_dataset(&self) -> Option<&str> {
        let path = self.catalog_path.as_ref()?;
        let mut parts = path.trim_start_matches('\\').split('\\');
        let first = parts.next()?;
        // a path with one part is the layer itself, sitting at the top
        parts.next().map(|_| first)
    }

    /// Annotation and dimension classes carry graphics an ordinary feature
    /// class does not.
    pub fn drawn_feature_type(&self) -> Option<&str> {
        match self.feature_type.as_deref() {
            Some(kind @ ("esriFTAnnotation" | "esriFTCoverageAnnotation" | "esriFTDimension")) => {
                Some(kind)
            }
            _ => None,
        }
    }
}

/// Parse what verne needs out of a layer definition. A definition verne cannot
/// read is not an error.
pub fn parse(xml: &str) -> Definition {
    let mut reader = Reader::from_str(xml);
    let mut definition = Definition::default();
    let mut elements: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut subtype = Subtype::default();
    let mut field = SubtypeField::default();
    let mut rule = AttributeRule::default();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                elements.push(local_name(e.name().as_ref()));
                text.clear();
            }
            Ok(Event::Text(e)) => text.push_str(&e.decode().unwrap_or_default()),
            Ok(Event::CData(e)) => text.push_str(&String::from_utf8_lossy(e.as_ref())),
            // quick-xml gives each entity and character reference as an event of its own
            Ok(Event::GeneralRef(e)) => text.push_str(&reference_text(&e)),
            Ok(Event::End(_)) => {
                let Some(name) = elements.pop() else { continue };
                let parent = elements.last().map(String::as_str).unwrap_or_default();
                let text = std::mem::take(&mut text);
                if elements.iter().any(|element| element == "AttributeRule") {
                    rule_element(&mut rule, &elements, &name, text);
                    continue;
                }
                let value = text.trim().to_string();
                match name.as_str() {
                    "CatalogPath" => definition.catalog_path = some(value),
                    "FeatureType" => definition.feature_type = some(value),
                    "SubtypeFieldName" => definition.subtype_field = some(value),
                    "DefaultSubtypeCode" => definition.default_subtype = some(value),
                    "SubtypeName" => subtype.name = value,
                    "SubtypeCode" if parent == "Subtype" => subtype.code = value,
                    "DSID" if matches!(parent, "DEFeatureClassInfo" | "DETableInfo") => {
                        definition.dsid = some(value)
                    }
                    "OIDFieldName" => definition.object_id_field = some(value),
                    "GlobalIDFieldName" => definition.global_id_field = some(value),
                    "AttributeRule" => definition.attribute_rules.push(std::mem::take(&mut rule)),
                    "FieldName" if parent == "SubtypeFieldInfo" => field.name = value,
                    "DomainName" if parent == "SubtypeFieldInfo" => field.domain = some(value),
                    "DefaultValue" if parent == "SubtypeFieldInfo" => {
                        field.default_value = some(value)
                    }
                    "SubtypeFieldInfo" => {
                        if !field.is_empty() {
                            subtype.fields.push(std::mem::take(&mut field));
                        }
                    }
                    "Subtype" => definition.subtypes.push(std::mem::take(&mut subtype)),
                    _ => {}
                }
            }
            // a definition verne cannot parse is reported as one it did not get
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    definition
}

fn rule_element(rule: &mut AttributeRule, elements: &[String], name: &str, text: String) {
    let parent = elements.last().map(String::as_str).unwrap_or_default();
    let value = text.trim().to_string();
    if elements.iter().any(|element| element == "CheckParameters") {
        rule.has_check_parameters |= !value.is_empty();
        return;
    }
    match (parent, name) {
        ("TriggeringEvents", "String") => rule.triggering_events.push(value),
        ("TriggeringFields", _) => rule.triggering_fields.push(value),
        ("SubtypeCodes", _) => rule.subtype_codes.push(value),
        ("AttributeRule", "Name") => rule.name = value,
        ("AttributeRule", "Type") => rule.rule_type = value,
        ("AttributeRule", "EvaluationOrder") => rule.evaluation_order = some(value),
        ("AttributeRule", "FieldName") => rule.field_name = some(value),
        ("AttributeRule", "SubtypeCode") => rule.subtype_code = some(value),
        ("AttributeRule", "Description") => rule.description = some(text),
        ("AttributeRule", "ErrorNumber") => rule.error_number = some(value),
        ("AttributeRule", "ErrorMessage") => rule.error_message = some(text),
        ("AttributeRule", "UserEditable") => rule.user_editable = some(value),
        ("AttributeRule", "IsEnabled") => rule.is_enabled = some(value),
        ("AttributeRule", "ReferencesExternalService") => {
            rule.references_external_service = some(value)
        }
        ("AttributeRule", "ExcludeFromClientEvaluation") => {
            rule.exclude_from_client_evaluation = some(value)
        }
        ("AttributeRule", "ScriptExpression") => rule.script_expression = text,
        ("AttributeRule", "Category") => rule.category = some(value),
        ("AttributeRule", "Severity") => rule.severity = some(value),
        ("AttributeRule", "Tags") => rule.tags = some(value),
        ("AttributeRule", "Batch") => rule.batch = some(value),
        _ => {}
    }
}

pub(crate) fn reference_text(reference: &BytesRef) -> String {
    if let Ok(Some(character)) = reference.resolve_char_ref() {
        return character.to_string();
    }
    let name = String::from_utf8_lossy(reference);
    match resolve_predefined_entity(&name) {
        Some(text) => text.to_string(),
        None => format!("&{name};"),
    }
}

/// The element name without its namespace prefix: the blob uses `typens:` on
/// the root and bare names inside it.
pub(crate) fn local_name(raw: &[u8]) -> String {
    let name = String::from_utf8_lossy(raw);
    match name.split_once(':') {
        Some((_, local)) => local.to_string(),
        None => name.into_owned(),
    }
}

pub(crate) fn some(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

/// The root element of an item's definition, which is how the geodatabase says
/// what kind of item it is: `DEFeatureClassInfo`, `DETopology` and so on.
pub fn root_element(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                return Some(local_name(e.name().as_ref()));
            }
            Ok(Event::Decl(_)) | Ok(Event::Comment(_)) | Ok(Event::Text(_)) => {}
            _ => return None,
        }
    }
}
