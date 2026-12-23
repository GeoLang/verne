use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use verne_core::ItemKind;
use verne_core::sidecar::{
    BreakingRow, DatasetPlan, ExtractionLog, FeatureOp, NewTopologyRule, Sidecar, TopologyRuleKind,
};

use crate::{
    API, CalculationRules, LoadError, Loaded, Loader, Method, TopologyRuleBody, feature_lines,
    id_of, json_body, send_batches, topology_dataset_id,
};

// ─── Failed checks in the report ────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct DroppedTopologyRule {
    pub rule: NewTopologyRule,
    pub rows: Vec<BreakingRow>,
}

impl DroppedTopologyRule {
    pub fn log(&self, log: &mut ExtractionLog) {
        let rows: Vec<String> = self.rows.iter().map(row_line).collect();
        log_once(
            log,
            &self.rule.topology,
            ItemKind::DataModel,
            format!(
                "topology rule {} on {}",
                kind_name(self.rule.rule),
                self.rule.dataset
            ),
            format!(
                "not carried, ptolemy's check found {} violations: {}",
                rows.len(),
                rows.join("; ")
            ),
        );
    }

    pub fn sentence(&self) -> String {
        format!(
            "the rule {} on {} in the topology {} was not carried, ptolemy's check found {} violations:\n{}",
            kind_name(self.rule.rule),
            self.rule.dataset,
            self.rule.topology,
            self.rows.len(),
            row_lines(&self.rows)
        )
    }
}

pub fn log_refused_rows(log: &mut ExtractionLog, rows: &[BreakingRow]) {
    for row in rows {
        log_once(
            log,
            &row.dataset,
            ItemKind::FeatureCollection,
            format!("violation of {}", row.rule),
            format!("not committed, {}", row_line(row)),
        );
    }
}

fn log_once(
    log: &mut ExtractionLog,
    location: &str,
    kind: ItemKind,
    detail: String,
    reason: String,
) {
    log.not_converted(location, kind, detail, reason);
    let last = log.entries.len() - 1;
    if log.entries[..last].contains(&log.entries[last]) {
        log.entries.truncate(last);
    }
}

fn row_line(row: &BreakingRow) -> String {
    let object = match row.object_id {
        Some(object_id) => format!("object {object_id}, "),
        None => String::new(),
    };
    format!(
        "{}: {}: {object}feature {}: {}",
        row.dataset, row.rule, row.feature_id, row.message
    )
}

pub(crate) fn row_lines(rows: &[BreakingRow]) -> String {
    rows.iter().map(row_line).collect::<Vec<_>>().join("\n")
}

fn kind_name(kind: TopologyRuleKind) -> String {
    let name = serde_json::to_value(kind).expect("a rule kind serialises");
    name.as_str().expect("a rule kind is text").to_string()
}

// ─── The check routes ───────────────────────────────────────────────

#[derive(Serialize)]
struct CreateCheckBody {
    skip_calculation_rules: bool,
}

#[derive(Serialize)]
struct CheckEditsBody<'a> {
    branch_id: &'a str,
    operations: &'a [FeatureOp],
}

#[derive(Serialize)]
struct CheckTopologyRuleBody<'a> {
    dataset_id: &'a str,
    #[serde(flatten)]
    body: TopologyRuleBody<'a>,
}

#[derive(Deserialize)]
struct CheckAnswer {
    violations: Vec<Violation>,
}

#[derive(Deserialize)]
struct Violation {
    branch_id: String,
    feature_id: String,
    rule: String,
    message: String,
}

#[derive(Deserialize)]
struct StoredTopologyRule {
    covering_dataset_id: Option<String>,
}

pub(crate) struct CheckedTopologyRules<'a> {
    pub passed: Vec<&'a NewTopologyRule>,
    pub dropped: Vec<DroppedTopologyRule>,
}

impl Loader {
    pub(crate) fn check_topology_rules<'a>(
        &self,
        sidecar: &'a Sidecar,
        directory: &Path,
        loaded: &Loaded,
    ) -> Result<CheckedTopologyRules<'a>, LoadError> {
        let mut checked = CheckedTopologyRules {
            passed: Vec::new(),
            dropped: Vec::new(),
        };
        for rules in distinguishable_rules(&sidecar.topology_rules) {
            let mut rows = self.run_topology_check(sidecar, &rules, directory, loaded)?;
            for rule in rules {
                let kind = kind_name(rule.rule);
                let broken: Vec<BreakingRow> = rows
                    .extract_if(.., |row| row.dataset == rule.dataset && row.rule == kind)
                    .collect();
                if broken.is_empty() {
                    checked.passed.push(rule);
                } else {
                    checked.dropped.push(DroppedTopologyRule {
                        rule: rule.clone(),
                        rows: broken,
                    });
                }
            }
            if !rows.is_empty() {
                return Err(LoadError::CheckRefused(rows));
            }
        }
        Ok(checked)
    }

    fn run_topology_check(
        &self,
        sidecar: &Sidecar,
        rules: &[&NewTopologyRule],
        directory: &Path,
        loaded: &Loaded,
    ) -> Result<Vec<BreakingRow>, LoadError> {
        let mut bodies = Vec::new();
        let mut names: Vec<&str> = Vec::new();
        let mut coverings = Vec::new();
        for rule in rules {
            let body = CheckTopologyRuleBody {
                dataset_id: topology_dataset_id(loaded, rule, &rule.dataset)?,
                body: TopologyRuleBody::of(rule, loaded)?,
            };
            // ptolemy answers 409 for a rule on a dataset the check has no edits of
            let Some(plan) = sidecar.dataset(&rule.dataset) else {
                continue;
            };
            if !has_features(plan, directory)? {
                continue;
            }
            bodies.push(body);
            names.push(&rule.dataset);
            if let Some(covering) = &rule.covering_dataset {
                names.push(covering);
                coverings.push(Covering {
                    covered: &rule.dataset,
                    covering,
                });
            }
        }
        if bodies.is_empty() {
            return Ok(Vec::new());
        }
        let plans = sidecar
            .datasets
            .iter()
            .filter(|plan| names.contains(&plan.dataset.name.as_str()))
            .collect();
        let check = self.create_check(CalculationRules::Run)?;
        let plans = covering_first(plans, &coverings);
        self.send_check_edits(&check, &plans, directory, loaded)?;
        self.send(
            Method::Post,
            &format!("{API}/checks/{check}/topology-rules"),
            json_body(&bodies),
        )?;
        self.run_check(&check, &plans, directory, loaded)
    }

    pub(crate) fn changed_covering_first<'a>(
        &self,
        sidecar: &'a Sidecar,
        directory: &Path,
        loaded: &Loaded,
    ) -> Result<Vec<&'a DatasetPlan>, LoadError> {
        let mut changed = Vec::new();
        for plan in &sidecar.datasets {
            if has_features(plan, directory)? {
                changed.push(plan);
            }
        }
        let mut coverings = Vec::new();
        for plan in &changed {
            let covered = plan.dataset.name.as_str();
            let route = format!("{API}/datasets/{}/topology-rules", loaded.datasets[covered]);
            let answer = self.get(&route)?;
            let rules: Vec<StoredTopologyRule> =
                serde_json::from_value(answer.clone()).map_err(|_| LoadError::BadAnswer {
                    route,
                    body: answer.to_string(),
                })?;
            for covering_id in rules
                .iter()
                .filter_map(|rule| rule.covering_dataset_id.as_ref())
            {
                let covering = loaded.datasets.iter().find(|(_, id)| *id == covering_id);
                if let Some((covering, _)) = covering {
                    coverings.push(Covering { covered, covering });
                }
            }
        }
        Ok(covering_first(changed, &coverings))
    }

    pub(crate) fn check_delta(
        &self,
        changed: &[&DatasetPlan],
        directory: &Path,
        loaded: &Loaded,
    ) -> Result<(), LoadError> {
        if changed.is_empty() {
            return Ok(());
        }
        let check = self
            .create_check(CalculationRules::Skip)
            .map_err(|error| match error {
                LoadError::Refused {
                    status: 403, body, ..
                } => LoadError::MissingDeltaScope { body },
                other => other,
            })?;
        self.send_check_edits(&check, changed, directory, loaded)?;
        let rows = self.run_check(&check, changed, directory, loaded)?;
        if rows.is_empty() {
            return Ok(());
        }
        Err(LoadError::CheckRefused(rows))
    }

    fn create_check(&self, calculation_rules: CalculationRules) -> Result<String, LoadError> {
        let route = format!("{API}/checks");
        let body = self.post(
            &route,
            &CreateCheckBody {
                skip_calculation_rules: calculation_rules == CalculationRules::Skip,
            },
        )?;
        id_of(&route, &body)
    }

    fn send_check_edits(
        &self,
        check: &str,
        plans: &[&DatasetPlan],
        directory: &Path,
        loaded: &Loaded,
    ) -> Result<(), LoadError> {
        let route = format!("{API}/checks/{check}/edits");
        for plan in plans {
            let branch_id = &loaded.branches[&plan.dataset.name];
            send_batches(plan, directory, |operations| {
                let body = CheckEditsBody {
                    branch_id,
                    operations,
                };
                self.send(Method::Post, &route, json_body(&body)).map(drop)
            })?;
        }
        Ok(())
    }

    fn run_check(
        &self,
        check: &str,
        plans: &[&DatasetPlan],
        directory: &Path,
        loaded: &Loaded,
    ) -> Result<Vec<BreakingRow>, LoadError> {
        let route = format!("{API}/checks/{check}/run");
        let answer = self.post(&route, &serde_json::json!({}))?;
        let answer: CheckAnswer =
            serde_json::from_value(answer.clone()).map_err(|_| LoadError::BadAnswer {
                route,
                body: answer.to_string(),
            })?;
        let mut rows = Vec::with_capacity(answer.violations.len());
        for violation in answer.violations {
            let (dataset, _) = loaded
                .branches
                .iter()
                .find(|(_, id)| **id == violation.branch_id)
                .ok_or(LoadError::UnknownCheckBranch(violation.branch_id))?;
            rows.push(BreakingRow {
                dataset: dataset.clone(),
                rule: violation.rule,
                object_id: None,
                feature_id: violation.feature_id,
                message: violation.message,
            });
        }
        for plan in plans {
            add_object_ids(&mut rows, plan, directory)?;
        }
        Ok(rows)
    }
}

fn has_features(plan: &DatasetPlan, directory: &Path) -> Result<bool, LoadError> {
    Ok(feature_lines(plan, directory)?.next().is_some())
}

fn distinguishable_rules(rules: &[NewTopologyRule]) -> Vec<Vec<&NewTopologyRule>> {
    let mut checks: Vec<Vec<&NewTopologyRule>> = Vec::new();
    for rule in rules {
        // ptolemy names a violation's rule by its kind and branch only
        let free = checks.iter_mut().find(|check| {
            !check
                .iter()
                .any(|sent| sent.dataset == rule.dataset && sent.rule == rule.rule)
        });
        match free {
            Some(check) => check.push(rule),
            None => checks.push(vec![rule]),
        }
    }
    checks
}

struct Covering<'a> {
    covered: &'a str,
    covering: &'a str,
}

fn covering_first<'a>(
    mut waiting: Vec<&'a DatasetPlan>,
    coverings: &[Covering],
) -> Vec<&'a DatasetPlan> {
    let mut ordered = Vec::with_capacity(waiting.len());
    while !waiting.is_empty() {
        let is_waiting = |name: &str| waiting.iter().any(|plan| plan.dataset.name == name);
        let ready = waiting.iter().position(|plan| {
            !coverings.iter().any(|pair| {
                pair.covered == plan.dataset.name
                    && pair.covering != pair.covered
                    && is_waiting(pair.covering)
            })
        });
        // esri topologies can have two datasets that cover each other
        ordered.push(waiting.remove(ready.unwrap_or(0)));
    }
    ordered
}

fn add_object_ids(
    rows: &mut [BreakingRow],
    plan: &DatasetPlan,
    directory: &Path,
) -> Result<(), LoadError> {
    let Some(object_id_field) = &plan.object_id_field else {
        return Ok(());
    };
    let mut broken: BTreeMap<String, Vec<&mut BreakingRow>> = BTreeMap::new();
    for row in rows
        .iter_mut()
        .filter(|row| row.dataset == plan.dataset.name)
    {
        broken.entry(row.feature_id.clone()).or_default().push(row);
    }
    if broken.is_empty() {
        return Ok(());
    }
    for line in feature_lines(plan, directory)? {
        let (feature_id, properties) = match line?.operation {
            FeatureOp::Insert(feature) => (feature.feature_id, Some(feature.properties)),
            FeatureOp::Update(feature) => (feature.feature_id, feature.properties),
            FeatureOp::Delete(_) => continue,
        };
        let object_id = properties
            .as_ref()
            .and_then(|properties| properties.get(object_id_field))
            .and_then(serde_json::Value::as_i64);
        for row in broken.get_mut(&feature_id).into_iter().flatten() {
            row.object_id = object_id;
        }
    }
    Ok(())
}
