use ptolemy_arcade::{FeatureSetName, Program};

use crate::model::{Item, ItemKind, Target, Verdict};
use crate::sidecar::{AttributeRuleType, NewAttributeRule, NewRelationship};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsriAttributeRule {
    pub name: String,
    pub rule_type: String,
    pub triggering_events: Vec<String>,
    pub triggering_fields: Vec<String>,
    pub evaluation_order: i32,
    pub field_name: Option<String>,
    pub subtype_code: i32,
    pub subtype_codes: Vec<i32>,
    pub description: Option<String>,
    pub error_number: i32,
    pub error_message: Option<String>,
    pub severity: i32,
    pub user_editable: bool,
    pub is_enabled: bool,
    pub references_external_service: bool,
    pub exclude_from_client_evaluation: bool,
    pub script_expression: String,
    pub has_check_parameters: bool,
    pub category: Option<i64>,
    pub tags: Option<String>,
    pub batch: bool,
}

pub enum ClassRead {
    OwnClass,
    OtherClass(String),
}

pub struct JudgedAttributeRule {
    pub item: Item,
    pub carried: Option<NewAttributeRule>,
}

// -1 is how arcgis writes an error number, severity or subtype code nobody set
const UNSET: i32 = -1;

// a rule with no category has -1 from a feature service and the largest 32 bit integer in a geodatabase
const NO_CATEGORY: [i64; 2] = [-1, i32::MAX as i64];

fn trigger(event: &str) -> Result<&'static str, String> {
    match event {
        "esriARTEInsert" => Ok("insert"),
        "esriARTEUpdate" => Ok("update"),
        "esriARTEDelete" => Ok("delete"),
        other => Err(format!(
            "the rule is triggered by {other}, and ptolemy's triggers are insert, update and delete"
        )),
    }
}

fn supported_program(script: &str) -> Result<Program, String> {
    if script.trim().is_empty() {
        return Err("the rule has no Arcade expression, which is how ArcGIS stores a Data Reviewer check, and ptolemy runs Arcade only".into());
    }
    let program = ptolemy_arcade::parse(script)
        .map_err(|error| format!("ptolemy cannot parse the expression: {error}"))?;
    let unsupported = program.unsupported_functions();
    if !unsupported.is_empty() {
        return Err(format!(
            "the expression uses {}, outside the Arcade subset ptolemy runs",
            unsupported.join(", ")
        ));
    }
    Ok(program)
}

fn read_classes(
    program: &Program,
    find_class: impl Fn(&str) -> Option<ClassRead>,
) -> Result<Vec<String>, String> {
    let mut others = Vec::new();
    for name in program.feature_set_names() {
        let FeatureSetName::Literal(name) = name else {
            return Err("the expression passes FeatureSetByName a class name that is not a string literal, so verne cannot tell which class it reads".into());
        };
        match find_class(&name) {
            None => {
                return Err(format!(
                    "the expression reads the class {name}, which is none of the classes this source extracts"
                ));
            }
            Some(ClassRead::OwnClass) => {}
            Some(ClassRead::OtherClass(class)) => {
                if !others.contains(&class) {
                    others.push(class);
                }
            }
        }
    }
    Ok(others)
}

fn read_relationships(
    program: &Program,
    class: &str,
    other_classes: &[String],
    created: &[NewRelationship],
) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for name in program.relationship_names() {
        let FeatureSetName::Literal(name) = name else {
            return Err("the expression passes FeatureSetByRelationshipName a name that is not a string literal, so verne cannot tell which relationship class it reads".into());
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let named: Vec<&NewRelationship> = created
        .iter()
        .filter(|relationship| names.contains(&relationship.name))
        .collect();
    let mut classes_read: Vec<&str> = other_classes.iter().map(String::as_str).collect();
    classes_read.push(class);
    let mut at = 0;
    while let Some(&read) = classes_read.get(at) {
        at += 1;
        for relationship in named.iter().filter(|held| held.relates(read)) {
            for side in [
                &relationship.origin_dataset,
                &relationship.destination_dataset,
            ] {
                if !classes_read.contains(&side.as_str()) {
                    classes_read.push(side);
                }
            }
        }
    }
    for name in &names {
        let is_related = named
            .iter()
            .any(|held| held.name == *name && classes_read.iter().any(|read| held.relates(read)));
        if !is_related {
            return Err(format!(
                "the expression reads the relationship class {name}, and the load creates no class of that name for a class the rule reads, so ptolemy would refuse every write that runs the rule"
            ));
        }
    }
    Ok(names)
}

struct Carried {
    rule: NewAttributeRule,
    losses: Vec<String>,
    reads: Vec<String>,
    relationships: Vec<String>,
}

fn carry(
    class: &str,
    rule: &EsriAttributeRule,
    created: &[NewRelationship],
    find_class: impl Fn(&str) -> Option<ClassRead>,
) -> Result<Carried, String> {
    let rule_type = match rule.rule_type.as_str() {
        "esriARTCalculation" => AttributeRuleType::Calculation,
        "esriARTConstraint" => AttributeRuleType::Constraint,
        "esriARTValidation" => AttributeRuleType::Validation,
        other => {
            return Err(format!(
                "the rule's type is \"{other}\", and ptolemy runs calculation, constraint and validation rules"
            ));
        }
    };
    if rule.references_external_service {
        return Err(
            "the rule references an external service, which ptolemy's Arcade cannot call".into(),
        );
    }
    let program = supported_program(&rule.script_expression)?;
    let reads = read_classes(&program, find_class)?;
    let relationships = read_relationships(&program, class, &reads, created)?;
    let batch = match (rule_type, rule.batch) {
        (AttributeRuleType::Constraint, true) => {
            return Err(
                "the rule is a constraint marked batch, and ptolemy refuses a batch constraint"
                    .into(),
            );
        }
        // arcgis runs every validation rule as a batch rule
        (AttributeRuleType::Validation, _) => true,
        (_, batch) => batch,
    };
    let trigger_event = match batch {
        true => String::new(),
        false => rule
            .triggering_events
            .iter()
            .map(|event| trigger(event))
            .collect::<Result<Vec<_>, _>>()?
            .join(","),
    };
    if !batch && trigger_event.is_empty() {
        return Err(
            "the rule is not a batch rule and names no triggering event, so nothing would run it"
                .into(),
        );
    }
    let needs_message = rule_type != AttributeRuleType::Calculation;
    if needs_message
        && rule
            .error_message
            .as_deref()
            .is_none_or(|message| message.trim().is_empty())
    {
        return Err("the rule has no error message, and ptolemy refuses a constraint or validation rule without one".into());
    }

    let mut losses = Vec::new();
    if rule.exclude_from_client_evaluation {
        losses.push("the rule is excluded from evaluation in the client, and ptolemy has no field for that flag; it evaluates every rule on the server".to_string());
    }
    if let Some(category) = rule
        .category
        .filter(|category| !NO_CATEGORY.contains(category))
    {
        losses.push(format!(
            "the rule's category ({category}) has no field in ptolemy"
        ));
    }
    if let Some(tags) = &rule.tags {
        losses.push(format!("the rule's tags ({tags}) have no field in ptolemy"));
    }
    if rule.has_check_parameters {
        losses.push("the rule's check parameters have no field in ptolemy".to_string());
    }
    let severity = Some(rule.severity).filter(|severity| (1..=5).contains(severity));
    if severity.is_none() && rule.severity != UNSET {
        losses.push(format!(
            "the rule's severity is {}, and ptolemy takes 1 to 5, so it is created with none",
            rule.severity
        ));
    }
    let subtype_codes = match (rule.subtype_codes.as_slice(), rule.subtype_code) {
        ([], UNSET) => None,
        ([], code) => Some(vec![code]),
        (codes, _) => Some(codes.to_vec()),
    };
    Ok(Carried {
        rule: NewAttributeRule {
            name: rule.name.clone(),
            rule_type,
            trigger_event,
            field_name: rule.field_name.clone(),
            expression: rule.script_expression.clone(),
            error_message: rule.error_message.clone(),
            enabled: rule.is_enabled,
            execution_order: rule.evaluation_order,
            subtype_codes,
            triggering_fields: Some(rule.triggering_fields.clone())
                .filter(|fields| !fields.is_empty()),
            is_editable: rule.user_editable,
            error_number: Some(rule.error_number).filter(|number| *number != UNSET),
            severity,
            description: rule.description.clone(),
            batch,
        },
        losses,
        reads,
        relationships,
    })
}

fn detail(name: &str, carried: &Carried) -> String {
    let rule = &carried.rule;
    let mut detail = format!(
        "attribute rule \"{name}\", {}",
        match rule.rule_type {
            AttributeRuleType::Calculation => "calculation",
            AttributeRuleType::Constraint => "constraint",
            AttributeRuleType::Validation => "validation",
        }
    );
    if let Some(field) = &rule.field_name {
        detail.push_str(&format!(" of {field}"));
    }
    match rule.batch {
        true => detail.push_str(", batch"),
        false => detail.push_str(&format!(" on {}", rule.trigger_event.replace(',', ", "))),
    }
    if !rule.enabled {
        detail.push_str(", disabled");
    }
    if !carried.relationships.is_empty() {
        detail.push_str(&format!(
            ", reads related rows through {}",
            carried.relationships.join(", ")
        ));
    }
    if !carried.reads.is_empty() {
        detail.push_str(&format!(
            ", reads {}, so loading it needs `verne load --project`",
            carried.reads.join(", ")
        ));
    }
    detail
}

pub fn judge_attribute_rule(
    class: &str,
    name: &str,
    rule: Result<EsriAttributeRule, String>,
    created: &[NewRelationship],
    find_class: impl Fn(&str) -> Option<ClassRead>,
) -> JudgedAttributeRule {
    let item =
        |detail: String, verdict| Item::new(class, ItemKind::AttributeSchema, detail, verdict);
    match rule.and_then(|rule| carry(class, &rule, created, find_class)) {
        Err(reason) => JudgedAttributeRule {
            item: item(
                format!("attribute rule \"{name}\""),
                Verdict::unsupported(reason),
            ),
            carried: None,
        },
        Ok(carried) => JudgedAttributeRule {
            item: item(
                detail(name, &carried),
                Verdict::with_losses(Target::Ptolemy, carried.losses),
            ),
            carried: Some(carried.rule),
        },
    }
}
