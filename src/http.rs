use crate::datasets::{Dataset, is_valid_name};
use crate::sparql::{self, Params};
use crate::{App, backup};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use oxhttp::model::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use oxhttp::model::{Body, Request, Response, StatusCode};
use oxigraph::io::{RdfFormat, RdfParser};
use oxigraph::model::{GraphName, NamedNode};
use serde_json::{Value, json};
use std::fmt;
use std::io::{self, Read};
use std::sync::Arc;
use std::thread;

const MAX_BODY_SIZE: u64 = 128 * 1024 * 1024;

pub type HttpError = (StatusCode, String);

pub fn handle(app: &Arc<App>, request: &mut Request<Body>) -> Response<Body> {
    // Like Fuseki, the ping doesn't require authentication
    if request.uri().path() != "/$/ping" {
        if let Err(e) = authenticate(app, request) {
            return e;
        }
    }
    route(app, request).unwrap_or_else(|(status, message)| error(status, message))
}

fn authenticate(app: &App, request: &Request<Body>) -> Result<(), Response<Body>> {
    let Some(password) = &app.config.password else {
        return Ok(());
    };
    let expected = format!("{}:{password}", app.config.user);
    let given = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Basic "))
        .and_then(|h| STANDARD.decode(h.trim()).ok());
    if given.as_deref() == Some(expected.as_bytes()) {
        Ok(())
    } else {
        Err(Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(WWW_AUTHENTICATE, "Basic realm=\"oxigraph\"")
            .body(Body::empty())
            .unwrap())
    }
}

fn route(app: &Arc<App>, request: &mut Request<Body>) -> Result<Response<Body>, HttpError> {
    let path = request.uri().path().to_owned();
    let segments = path.trim_matches('/').split('/').collect::<Vec<_>>();
    let method = request.method().as_str().to_owned();
    match (segments.as_slice(), method.as_str()) {
        (["$", "ping"], "GET" | "POST") => text(StatusCode::OK, chrono::Utc::now().to_rfc3339()),
        (["$", "server"], "GET") => json_response(
            StatusCode::OK,
            json!({
                "version": env!("CARGO_PKG_VERSION"),
                "openDatasets": app.datasets.open_count(),
                "datasets": app.datasets.list().map_err(internal_server_error)?.into_iter().map(dataset_json).collect::<Vec<_>>(),
            }),
        ),
        (["$", "datasets"], "GET") => json_response(
            StatusCode::OK,
            json!({ "datasets": app.datasets.list().map_err(internal_server_error)?.into_iter().map(dataset_json).collect::<Vec<_>>() }),
        ),
        (["$", "datasets"], "POST") => create_dataset(app, request),
        (["$", "datasets", name], "GET") => {
            if app.datasets.exists(name) {
                json_response(StatusCode::OK, dataset_json((*name).to_owned()))
            } else {
                Err(not_found(name))
            }
        }
        (["$", "datasets", name], "DELETE") => {
            if app.datasets.delete(name).map_err(internal_server_error)? {
                empty(StatusCode::OK)
            } else {
                Err(not_found(name))
            }
        }
        (["$", "backup", name], "POST") => {
            if !app.datasets.exists(name) {
                return Err(not_found(name));
            }
            let id = backup::start(app, name).map_err(internal_server_error)?;
            json_response(
                StatusCode::ACCEPTED,
                json!({ "taskId": id.to_string(), "requestId": id }),
            )
        }
        (["$", "tasks"], "GET") => json_response(StatusCode::OK, app.tasks.list()),
        (["$", "tasks", id], "GET") => {
            let task = id.parse().ok().and_then(|id| app.tasks.get(id));
            match task {
                Some(task) => json_response(StatusCode::OK, task),
                None => Err((StatusCode::NOT_FOUND, format!("Task not found: {id}"))),
            }
        }
        (["$", ..], _) => Err((StatusCode::NOT_FOUND, format!("Not found: {path}"))),
        ([name], _) => sparql_endpoint(app, name, request, true, true),
        ([name, "query" | "sparql"], _) => sparql_endpoint(app, name, request, true, name_is_sparql(&path)),
        ([name, "update"], _) => sparql_endpoint(app, name, request, false, true),
        ([name, "data"], _) => data_endpoint(app, name, request),
        _ => Err((StatusCode::NOT_FOUND, format!("Not found: {path}"))),
    }
}

fn name_is_sparql(path: &str) -> bool {
    path.trim_end_matches('/').ends_with("/sparql")
}

fn dataset_json(name: String) -> Value {
    json!({ "ds.name": format!("/{name}"), "ds.state": true })
}

fn get_store(app: &App, name: &str) -> Result<Arc<Dataset>, HttpError> {
    app.datasets
        .get(name)
        .map_err(internal_server_error)?
        .ok_or_else(|| not_found(name))
}

/// Accepts a Fuseki assembler (only `fuseki:name` is read) or a `dbName` parameter
fn create_dataset(app: &App, request: &mut Request<Body>) -> Result<Response<Body>, HttpError> {
    let mut params = Params::parse(request.uri().query().unwrap_or_default().as_bytes());
    let name = match content_type(request).as_deref() {
        Some("text/turtle") => {
            let body = String::from_utf8(limited_body(request)?).map_err(bad_request)?;
            assembler_name(&body).ok_or_else(|| bad_request("No fuseki:name found in the assembler"))?
        }
        Some("application/x-www-form-urlencoded") => {
            params = params.merge(Params::parse(&limited_body(request)?))?;
            params.remove_single("dbName")?.unwrap_or_default()
        }
        _ => params.remove_single("dbName")?.unwrap_or_default(),
    };
    let name = name.trim_start_matches('/');
    if !is_valid_name(name) {
        return Err(bad_request(format!("Invalid dataset name: '{name}'")));
    }
    if app.datasets.create(name).map_err(internal_server_error)? {
        empty(StatusCode::OK)
    } else {
        Err((StatusCode::CONFLICT, format!("Dataset already exists: /{name}")))
    }
}

fn assembler_name(assembler: &str) -> Option<String> {
    let start = assembler.find("fuseki:name")? + "fuseki:name".len();
    let rest = assembler[start..].trim_start().strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_owned())
}

fn sparql_endpoint(
    app: &App,
    name: &str,
    request: &mut Request<Body>,
    allow_query: bool,
    allow_update: bool,
) -> Result<Response<Body>, HttpError> {
    let url_params = Params::parse(request.uri().query().unwrap_or_default().as_bytes());
    let (operation, mut params) = match request.method().as_str() {
        "GET" => {
            let mut params = url_params;
            match params.remove_single("query")? {
                Some(query) => (Operation::Query(query), params),
                None => return Err(bad_request("The query parameter must be set")),
            }
        }
        "POST" => match content_type(request).as_deref() {
            Some("application/sparql-query") => (Operation::Query(limited_string_body(request)?), url_params),
            Some("application/sparql-update") => (Operation::Update(limited_string_body(request)?), url_params),
            Some("application/x-www-form-urlencoded") => {
                let mut params = url_params.merge(Params::parse(&limited_body(request)?))?;
                if let Some(query) = params.remove_single("query")? {
                    (Operation::Query(query), params)
                } else if let Some(update) = params.remove_single("update")? {
                    (Operation::Update(update), params)
                } else {
                    return Err(bad_request("A query or update parameter must be set"));
                }
            }
            Some(other) => {
                return Err((
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    format!("Unsupported Content-Type: {other}"),
                ));
            }
            None => return Err(bad_request("No Content-Type given")),
        },
        _ => return Err(method_not_allowed()),
    };
    let store = get_store(app, name)?;
    match operation {
        Operation::Query(query) if allow_query => {
            sparql::query(&store, &query, params, request, app.config.query_timeout)
        }
        Operation::Update(update) if allow_update => {
            params.remove_all("update");
            let _lock = store.lock_writes();
            sparql::update(&store, &update, params)
        }
        _ => Err(method_not_allowed()),
    }
}

enum Operation {
    Query(String),
    Update(String),
}

/// Graph Store Protocol on the whole dataset, or on a graph with `?graph=` or `?default`
fn data_endpoint(app: &App, name: &str, request: &mut Request<Body>) -> Result<Response<Body>, HttpError> {
    let mut params = Params::parse(request.uri().query().unwrap_or_default().as_bytes());
    let graph = if let Some(graph) = params.remove_single("graph")? {
        Some(GraphName::from(NamedNode::new(graph).map_err(bad_request)?))
    } else if params.contains("default") {
        Some(GraphName::DefaultGraph)
    } else {
        None
    };
    let store = get_store(app, name)?;
    match request.method().as_str() {
        "GET" => {
            let format = sparql::rdf_format(request, RdfFormat::NQuads)?;
            if graph.is_none() && !format.supports_datasets() {
                return Err(bad_request(format!(
                    "{} cannot serialize a whole dataset, use N-Quads or TriG",
                    format.name()
                )));
            }
            let (reader, writer) = io::pipe().map_err(internal_server_error)?;
            let dataset = name.to_owned();
            thread::Builder::new()
                .name(format!("dump {dataset}"))
                .spawn(move || {
                    let result = match graph {
                        Some(graph) => store.dump_graph_to_writer(&graph, format, writer).map(|_| ()),
                        None => store.dump_to_writer(format, writer).map(|_| ()),
                    };
                    if let Err(e) = result {
                        eprintln!("Dump of dataset {dataset} failed: {e}");
                    }
                })
                .map_err(internal_server_error)?;
            Response::builder()
                .header(CONTENT_TYPE, format.media_type())
                .body(Body::from_read(reader))
                .map_err(internal_server_error)
        }
        method @ ("POST" | "PUT") => {
            let _lock = store.lock_writes();
            let content_type = content_type(request).ok_or_else(|| bad_request("No Content-Type given"))?;
            let format = RdfFormat::from_media_type(&content_type)
                .ok_or_else(|| (StatusCode::UNSUPPORTED_MEDIA_TYPE, format!("Unsupported Content-Type: {content_type}")))?;
            if method == "PUT" {
                match &graph {
                    Some(graph @ GraphName::NamedNode(_)) | Some(graph @ GraphName::DefaultGraph) => {
                        store.clear_graph(graph).map_err(internal_server_error)?
                    }
                    Some(GraphName::BlankNode(_)) => unreachable!(),
                    None => store.clear().map_err(internal_server_error)?,
                }
            }
            let mut parser = RdfParser::from_format(format);
            if let Some(GraphName::NamedNode(graph)) = &graph {
                parser = parser.with_default_graph(graph.clone());
            }
            let mut loader = store.bulk_loader();
            loader
                .load_from_reader(parser, request.body_mut())
                .map_err(bad_request)?;
            loader.commit().map_err(internal_server_error)?;
            empty(StatusCode::NO_CONTENT)
        }
        _ => Err(method_not_allowed()),
    }
}

fn content_type(request: &Request<Body>) -> Option<String> {
    let value = request.headers().get(CONTENT_TYPE)?.to_str().ok()?;
    Some(value.split(';').next().unwrap_or(value).trim().to_ascii_lowercase())
}

fn limited_body(request: &mut Request<Body>) -> Result<Vec<u8>, HttpError> {
    let mut payload = Vec::new();
    request
        .body_mut()
        .take(MAX_BODY_SIZE + 1)
        .read_to_end(&mut payload)
        .map_err(internal_server_error)?;
    if payload.len() as u64 > MAX_BODY_SIZE {
        return Err(bad_request(format!("Body is limited to {MAX_BODY_SIZE} bytes")));
    }
    Ok(payload)
}

fn limited_string_body(request: &mut Request<Body>) -> Result<String, HttpError> {
    String::from_utf8(limited_body(request)?).map_err(|e| bad_request(format!("Invalid UTF-8 body: {e}")))
}

fn json_response(status: StatusCode, value: Value) -> Result<Response<Body>, HttpError> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(value.to_string().into())
        .map_err(internal_server_error)
}

fn text(status: StatusCode, message: String) -> Result<Response<Body>, HttpError> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(message.into())
        .map_err(internal_server_error)
}

fn empty(status: StatusCode) -> Result<Response<Body>, HttpError> {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .map_err(internal_server_error)
}

fn error(status: StatusCode, message: impl fmt::Display) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(message.to_string().into())
        .unwrap()
}

fn not_found(name: &str) -> HttpError {
    (StatusCode::NOT_FOUND, format!("Dataset not found: /{name}"))
}

fn method_not_allowed() -> HttpError {
    (StatusCode::METHOD_NOT_ALLOWED, "Method not allowed".into())
}

pub fn bad_request(message: impl fmt::Display) -> HttpError {
    (StatusCode::BAD_REQUEST, message.to_string())
}

pub fn internal_server_error(message: impl fmt::Display) -> HttpError {
    eprintln!("Internal server error: {message}");
    (StatusCode::INTERNAL_SERVER_ERROR, message.to_string())
}
