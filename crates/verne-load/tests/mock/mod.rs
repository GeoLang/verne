//! A ptolemy scripted on a socket.
//!
//! The live test is where a request body is held against the real API, and a
//! mock cannot do that job. This is for the parts of a load that only a real
//! request shows: which routes were asked, in what order, and with what in them.
//! Reading a request and answering it is all that lives here, so each test
//! writes its own routes.

// each test binary compiles this module whole, so a helper one of them does not
// call is unused there and used in the next one over
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use ptolemy_arcade::FeatureSetName;

/// One request the loader made, as the socket saw it.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub body: String,
    pub token: String,
}

impl Seen {
    /// The body as JSON, which every body the loader sends is.
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| {
            panic!(
                "{} {} carried {}: {error}",
                self.method, self.path, self.body
            )
        })
    }
}

/// A ptolemy answering from a handler instead of a database, remembering what it
/// was asked.
pub struct Ptolemy {
    pub url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Ptolemy {
    /// A ptolemy answering every request through `handler`. A route the handler
    /// does not know is a panic rather than a 404: a missing fixture must be
    /// louder than a wrong assertion.
    pub fn answering(handler: impl Fn(&Seen) -> String + Send + 'static) -> Ptolemy {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}", listener.local_addr().expect("the address"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        // detached: the test ends with the process, and a listener with nothing
        // left to answer costs nothing
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.expect("a connection");
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                recorded
                    .lock()
                    .expect("the request log")
                    .push(request.clone());
                let answer = handler(&request);
                stream.write_all(answer.as_bytes()).expect("an answer");
                stream.flush().expect("a flushed answer");
            }
        });
        Ptolemy { url, seen }
    }

    /// What it was asked, as `(method, path)`, in order.
    pub fn calls(&self) -> Vec<(String, String)> {
        self.seen
            .lock()
            .expect("the request log")
            .iter()
            .map(|held| (held.method.clone(), held.path.clone()))
            .collect()
    }

    /// The one request that was `method path`.
    pub fn call(&self, method: &str, path: &str) -> Seen {
        self.seen
            .lock()
            .expect("the request log")
            .iter()
            .find(|held| held.method == method && held.path == path)
            .cloned()
            .unwrap_or_else(|| panic!("no {method} {path} was made: {:#?}", self.calls()))
    }

    /// Every request that was `method` on a path ending in `suffix`.
    pub fn matching(&self, method: &str, suffix: &str) -> Vec<Seen> {
        self.seen
            .lock()
            .expect("the request log")
            .iter()
            .filter(|held| held.method == method && held.path.ends_with(suffix))
            .cloned()
            .collect()
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> Option<Seen> {
    let mut reader = BufReader::new(stream.try_clone().expect("a second handle"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("a request line");
    let mut words = line.split_whitespace();
    let method = words.next()?.to_string();
    let path = words.next()?.to_string();
    let mut length = 0usize;
    let mut token = String::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).expect("a header");
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().expect("a content length");
        }
        if name.eq_ignore_ascii_case("authorization") {
            token = value.trim().trim_start_matches("Bearer ").to_string();
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).expect("the body");
    Some(Seen {
        method,
        path,
        body: String::from_utf8_lossy(&body).into_owned(),
        token,
    })
}

/// A 200 with a JSON body, which is how ptolemy answers a read.
pub fn ok(body: &serde_json::Value) -> String {
    answer("200 OK", &body.to_string())
}

/// A 201 with the row that was created, which is how it answers a POST.
pub fn created(body: &serde_json::Value) -> String {
    answer("201 Created", &body.to_string())
}

/// A 204, which is how it answers a delete and a schema PUT.
pub fn no_content() -> String {
    "HTTP/1.1 204 No Content\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string()
}

pub fn refused(status: &str, message: &str) -> String {
    answer(status, &serde_json::json!({ "error": message }).to_string())
}

fn answer(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: \
         close\r\n\r\n{body}",
        body.len()
    )
}

// ─── A ptolemy with rules ────────────────────────────────────────────

pub const EDITOR_TOKEN: &str = "editor";
pub const DELTA_TOKEN: &str = "tool ptolemy:read ptolemy:write ptolemy:arcgis-delta";
const BODY_LIMIT: usize = 2 * 1024 * 1024;

const COVERED_KINDS: [&str; 3] = [
    "must_be_covered_by_feature",
    "must_be_covered_by_dataset",
    "line_endpoints_must_be_covered_by",
];

#[derive(Clone)]
pub enum FoundBy {
    EveryCheck,
    TopologyRuleOfSubtype(Option<i32>),
}

#[derive(Clone)]
pub struct Broken {
    pub dataset: &'static str,
    pub rule: &'static str,
    pub feature_id: &'static str,
    pub message: &'static str,
    pub found_by: FoundBy,
}

#[derive(Default)]
struct Check {
    branches: BTreeSet<String>,
    topology_rules: Vec<serde_json::Value>,
}

#[derive(Default)]
struct Store {
    datasets: Vec<String>,
    projects: BTreeMap<String, String>,
    catalog_ids: BTreeMap<String, String>,
    domains: BTreeMap<String, Vec<String>>,
    branches: BTreeSet<String>,
    subtypes: BTreeSet<String>,
    topology_rules: Vec<serde_json::Value>,
    checks: BTreeMap<String, Check>,
    created: usize,
}

pub fn with_rules(
    loaded_datasets: &[&str],
    stored_topology_rules: Vec<serde_json::Value>,
    broken: Vec<Broken>,
) -> Ptolemy {
    let store = Mutex::new(Store {
        datasets: loaded_datasets
            .iter()
            .map(|name| name.to_string())
            .collect(),
        branches: loaded_datasets.iter().map(|name| branch_id(name)).collect(),
        topology_rules: stored_topology_rules,
        ..Store::default()
    });
    Ptolemy::answering(move |request| {
        let mut store = store.lock().expect("the store");
        store
            .answer(request, &broken)
            .unwrap_or_else(|(status, message)| refused(status, &message))
    })
}

pub fn dataset_id(name: &str) -> String {
    format!("dataset-{name}")
}

pub fn branch_id(name: &str) -> String {
    format!("branch-{name}")
}

type Refusal = (&'static str, String);

const BAD_REQUEST: &str = "400 Bad Request";
const FORBIDDEN: &str = "403 Forbidden";
const NOT_FOUND: &str = "404 Not Found";
const CONFLICT: &str = "409 Conflict";
const TOO_LARGE: &str = "413 Payload Too Large";

impl Store {
    fn answer(&mut self, request: &Seen, broken: &[Broken]) -> Result<String, Refusal> {
        if request.body.len() > BODY_LIMIT {
            return Err((TOO_LARGE, "length limit exceeded".into()));
        }
        let path: Vec<&str> = request
            .path
            .trim_start_matches("/api/v1/")
            .split('/')
            .collect();
        match (request.method.as_str(), path.as_slice()) {
            ("GET", ["datasets"]) => {
                let rows: Vec<serde_json::Value> = self
                    .datasets
                    .iter()
                    .map(|name| serde_json::json!({ "id": dataset_id(name), "name": name }))
                    .collect();
                Ok(ok(&rows.into()))
            }
            ("GET", ["datasets", dataset, "branches"]) => {
                let name = dataset.trim_start_matches("dataset-");
                Ok(ok(
                    &serde_json::json!([{ "id": branch_id(name), "name": "main" }]),
                ))
            }
            ("GET", ["datasets", dataset, "topology-rules"]) => {
                let rows: Vec<serde_json::Value> = self
                    .topology_rules
                    .iter()
                    .filter(|rule| rule["dataset_id"] == *dataset)
                    .cloned()
                    .collect();
                Ok(ok(&rows.into()))
            }
            ("POST", ["datasets"]) => {
                let name = text(&request.json(), "name")?;
                self.datasets.push(name.clone());
                if let Some(catalog_id) = request.json()["source_catalog_id"].as_str() {
                    self.catalog_ids
                        .insert(dataset_id(&name), catalog_id.to_lowercase());
                }
                Ok(created(&serde_json::json!({ "id": dataset_id(&name) })))
            }
            ("PUT", ["datasets", dataset, "project"]) => {
                if request.token.starts_with("tool") {
                    return Err((FORBIDDEN, "required tool scope missing".into()));
                }
                let project = text(&request.json(), "project_id")?;
                self.projects.insert(dataset.to_string(), project.clone());
                Ok(ok(
                    &serde_json::json!({ "dataset_id": dataset, "project_id": project }),
                ))
            }
            ("POST", ["datasets", dataset, "domains"]) => {
                let name = text(&request.json(), "name")?;
                self.domains
                    .entry(dataset.to_string())
                    .or_default()
                    .push(name);
                Ok(self.created())
            }
            ("PUT", ["datasets", dataset, "schema"]) => {
                let domains = self.domains.get(*dataset).cloned().unwrap_or_default();
                for field in request.json()["fields"].as_array().into_iter().flatten() {
                    if let Some(domain) = field["domain"].as_str()
                        && !domains.iter().any(|name| name == domain)
                    {
                        return Err((CONFLICT, format!("no domain '{domain}'")));
                    }
                }
                Ok(no_content())
            }
            ("POST", ["datasets", _, "symbology"]) => Ok(self.created()),
            ("POST", ["datasets", dataset, "subtypes"]) => {
                let first = self.subtypes.insert(dataset.to_string());
                if first && request.json()["is_default"] != true {
                    return Err((CONFLICT, "the first subtype must be the default".into()));
                }
                Ok(self.created())
            }
            ("POST", ["datasets", dataset, "branches"]) => {
                let id = branch_id(dataset.trim_start_matches("dataset-"));
                self.branches.insert(id.clone());
                Ok(created(&serde_json::json!({ "id": id })))
            }
            ("POST", ["datasets", _, "relationships"]) => Ok(self.created()),
            ("POST", ["datasets", dataset, "attribute-rules"]) => {
                let expression = text(&request.json(), "expression")?;
                let reads_another = ptolemy_arcade::parse(&expression)
                    .expect("arcade")
                    .feature_set_names()
                    .iter()
                    .any(|name| {
                        let FeatureSetName::Literal(title) = name else {
                            return true;
                        };
                        let own = self.catalog_ids.get(*dataset);
                        let id = title.trim_matches(['{', '}']).to_lowercase();
                        dataset_id(title) != *dataset && own != Some(&id)
                    });
                if reads_another && !self.projects.contains_key(*dataset) {
                    return Err((CONFLICT, "FeatureSetByName finds no dataset".into()));
                }
                Ok(self.created())
            }
            ("POST", ["datasets", _, "topology-rules"]) => {
                let body = request.json();
                if !body["dataset_id"].is_null() {
                    return Err((BAD_REQUEST, "unknown field `dataset_id`".into()));
                }
                self.accepts_topology_rule(&body)?;
                Ok(self.created())
            }
            ("POST", ["branches", branch, "commit"]) => {
                self.knows_branch(branch)?;
                skip_allowed(request)?;
                Ok(self.created())
            }
            ("POST", ["branches", _, "features", _, "attachments"]) => Ok(self.created()),
            ("POST", ["checks"]) => {
                skip_allowed(request)?;
                self.created += 1;
                let id = format!("check-{}", self.created);
                self.checks.insert(id.clone(), Check::default());
                Ok(created(&serde_json::json!({ "id": id })))
            }
            ("POST", ["checks", check, "edits"]) => {
                let body = request.json();
                let branch = text(&body, "branch_id")?;
                self.knows_branch(&branch)?;
                let operations = body["operations"]
                    .as_array()
                    .ok_or((BAD_REQUEST, "missing field `operations`".to_string()))?;
                let check = self.check(check)?;
                if !operations.is_empty() {
                    check.branches.insert(branch);
                }
                Ok(no_content())
            }
            ("POST", ["checks", check, "topology-rules"]) => {
                let rules: Vec<serde_json::Value> = serde_json::from_str(&request.body)
                    .map_err(|error| (BAD_REQUEST, error.to_string()))?;
                for rule in &rules {
                    text(rule, "dataset_id")?;
                    self.accepts_topology_rule(rule)?;
                }
                self.check(check)?.topology_rules.extend(rules);
                Ok(no_content())
            }
            ("POST", ["checks", check, "run"]) => {
                self.check(check)?;
                let check = self.checks.remove(*check).expect("the check was found");
                run(&check, broken)
            }
            (method, _) => panic!("no route for {method} {}", request.path),
        }
    }

    fn created(&mut self) -> String {
        self.created += 1;
        created(&serde_json::json!({ "id": format!("row-{}", self.created) }))
    }

    fn check(&mut self, id: &str) -> Result<&mut Check, Refusal> {
        self.checks
            .get_mut(id)
            .ok_or((NOT_FOUND, format!("check {id}")))
    }

    fn knows_branch(&self, id: &str) -> Result<(), Refusal> {
        match self.branches.contains(id) {
            true => Ok(()),
            false => Err((NOT_FOUND, format!("branch {id}"))),
        }
    }

    fn accepts_topology_rule(&self, body: &serde_json::Value) -> Result<(), Refusal> {
        let kind = text(body, "rule")?;
        if body["tolerance_srid"].is_null() == body["tolerance_crs_wkt"].is_null() {
            return Err((BAD_REQUEST, "needs exactly one tolerance CRS".into()));
        }
        let covering = &body["covering_dataset_id"];
        if COVERED_KINDS.contains(&kind.as_str()) == covering.is_null() {
            return Err((BAD_REQUEST, format!("{kind}: covering_dataset_id")));
        }
        let known = |id: &str| self.datasets.iter().any(|name| dataset_id(name) == id);
        match covering.as_str() {
            Some(id) if !known(id) => Err((NOT_FOUND, format!("dataset {id}"))),
            _ => Ok(()),
        }
    }
}

fn text(body: &serde_json::Value, field: &str) -> Result<String, Refusal> {
    body[field]
        .as_str()
        .map(str::to_string)
        .ok_or((BAD_REQUEST, format!("missing field `{field}`")))
}

fn skip_allowed(request: &Seen) -> Result<(), Refusal> {
    if request.json()["skip_calculation_rules"] == true
        && !request
            .token
            .split_whitespace()
            .any(|scope| scope == "ptolemy:arcgis-delta")
    {
        return Err((
            FORBIDDEN,
            "skip_calculation_rules needs a tool token with the ptolemy:arcgis-delta scope".into(),
        ));
    }
    Ok(())
}

fn run(check: &Check, broken: &[Broken]) -> Result<String, Refusal> {
    for rule in &check.topology_rules {
        let dataset = text(rule, "dataset_id")?;
        if !check
            .branches
            .contains(&dataset.replace("dataset-", "branch-"))
        {
            return Err((
                CONFLICT,
                format!("the check edits no branch of dataset {dataset}"),
            ));
        }
    }
    let violations: Vec<serde_json::Value> = broken
        .iter()
        .filter(|row| match row.found_by {
            FoundBy::EveryCheck => true,
            FoundBy::TopologyRuleOfSubtype(subtype) => check.topology_rules.iter().any(|rule| {
                rule["rule"] == row.rule
                    && rule["dataset_id"] == dataset_id(row.dataset)
                    && rule["subtype_code"] == serde_json::json!(subtype)
            }),
        })
        .map(|row| {
            serde_json::json!({
                "branch_id": branch_id(row.dataset),
                "feature_id": row.feature_id,
                "field": null,
                "rule": row.rule,
                "message": row.message,
            })
        })
        .collect();
    Ok(ok(&serde_json::json!({ "violations": violations })))
}
