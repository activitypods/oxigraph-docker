// SPARQL protocol handling adapted from oxigraph-cli (MIT OR Apache-2.0)
use crate::functions;
use crate::jsonld;
use crate::http::{HttpError, bad_request, internal_server_error};
use oxhttp::model::header::{ACCEPT, CONTENT_TYPE};
use oxhttp::model::{Body, Request, Response, StatusCode};
use oxigraph::io::{RdfFormat, RdfSerializer};
use oxigraph::model::{GraphName, IriParseError, NamedNode, NamedOrBlankNode};
use oxigraph::sparql::results::{QueryResultsFormat, QueryResultsSerializer};
use oxigraph::sparql::{CancellationToken, QueryResults};
use oxigraph::store::Store;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::thread;
use std::time::Duration;
use url::form_urlencoded;

pub struct Params(HashMap<String, Vec<String>>);

impl Params {
    pub fn parse(data: &[u8]) -> Self {
        let mut params: HashMap<_, Vec<_>> = HashMap::new();
        for (k, v) in form_urlencoded::parse(data) {
            params.entry(k.into_owned()).or_default().push(v.into_owned());
        }
        Self(params)
    }

    pub fn merge(mut self, other: Self) -> Result<Self, HttpError> {
        for (k, v) in other.0 {
            if self.0.contains_key(&k) {
                return Err(bad_request(format!(
                    "'{k}' cannot be set both in the body and the URL query"
                )));
            }
            self.0.insert(k, v);
        }
        Ok(self)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub fn remove_all(&mut self, key: &str) -> Vec<String> {
        self.0.remove(key).unwrap_or_default()
    }

    pub fn remove_single(&mut self, key: &str) -> Result<Option<String>, HttpError> {
        let mut values = self.remove_all(key);
        if values.len() > 1 {
            return Err(bad_request(format!("The parameter {key} must be set at most once")));
        }
        Ok(values.pop())
    }
}

fn named_nodes<T: From<NamedNode>>(iris: Vec<String>) -> Result<Vec<T>, HttpError> {
    iris.into_iter()
        .map(|e| Ok(NamedNode::new(e)?.into()))
        .collect::<Result<Vec<T>, IriParseError>>()
        .map_err(bad_request)
}

pub fn query(
    store: &Store,
    query: &str,
    mut params: Params,
    request: &Request<Body>,
    timeout: Option<u64>,
) -> Result<Response<Body>, HttpError> {
    let default_graph_uris = params.remove_all("default-graph-uri");
    let named_graph_uris = params.remove_all("named-graph-uri");

    let mut evaluator = functions::evaluator();
    if let Some(timeout) = timeout {
        let token = CancellationToken::new();
        evaluator = evaluator.with_cancellation_token(token.clone());
        thread::Builder::new()
            .name("query timeout".into())
            .spawn(move || {
                thread::sleep(Duration::from_secs(timeout));
                token.cancel();
            })
            .map_err(internal_server_error)?;
    }
    let mut prepared = evaluator.parse_query(query).map_err(bad_request)?;
    if params.contains("union-default-graph") {
        prepared.dataset_mut().set_default_graph_as_union();
    } else if !default_graph_uris.is_empty() || !named_graph_uris.is_empty() {
        prepared
            .dataset_mut()
            .set_default_graph(named_nodes::<GraphName>(default_graph_uris)?);
        prepared
            .dataset_mut()
            .set_available_named_graphs(named_nodes::<NamedOrBlankNode>(named_graph_uris)?);
    }

    // Results are buffered so that the store is not used anymore once the response is built
    let (body, content_type) = match prepared.on_store(store).execute().map_err(internal_server_error)? {
        QueryResults::Solutions(solutions) => {
            let format = results_format(request)?;
            let mut serializer = QueryResultsSerializer::from_format(format)
                .serialize_solutions_to_writer(Vec::new(), solutions.variables().to_vec())
                .map_err(internal_server_error)?;
            for solution in solutions {
                serializer
                    .serialize(&solution.map_err(internal_server_error)?)
                    .map_err(internal_server_error)?;
            }
            (serializer.finish().map_err(internal_server_error)?, format.media_type())
        }
        QueryResults::Boolean(result) => {
            let format = results_format(request)?;
            let body = QueryResultsSerializer::from_format(format)
                .serialize_boolean_to_writer(Vec::new(), result)
                .map_err(internal_server_error)?;
            (body, format.media_type())
        }
        QueryResults::Graph(triples) => {
            let format = rdf_format(request, RdfFormat::Turtle)?;
            if matches!(format, RdfFormat::JsonLd { .. }) {
                let body = jsonld::serialize(triples).map_err(internal_server_error)?;
                return Response::builder()
                    .header(CONTENT_TYPE, format.media_type())
                    .body(body.into())
                    .map_err(internal_server_error);
            }
            let mut serializer = RdfSerializer::from_format(format);
            for (name, iri) in prefixes(query) {
                serializer = serializer.with_prefix(name, iri).map_err(bad_request)?;
            }
            let mut serializer = serializer.for_writer(Vec::new());
            // Like Jena, which builds a graph from CONSTRUCT results
            let mut seen = HashSet::new();
            for triple in triples {
                let triple = triple.map_err(internal_server_error)?;
                if seen.insert(triple.clone()) {
                    serializer.serialize_triple(&triple).map_err(internal_server_error)?;
                }
            }
            (serializer.finish().map_err(internal_server_error)?, format.media_type())
        }
    };
    Response::builder()
        .header(CONTENT_TYPE, content_type)
        .body(body.into())
        .map_err(internal_server_error)
}

/// Prefixes declared in the query, which Jena reuses in its Turtle output
fn prefixes(query: &str) -> Vec<(&str, &str)> {
    let mut prefixes = Vec::new();
    let mut rest = query;
    loop {
        rest = rest.trim_start();
        if rest.starts_with('#') {
            rest = rest.split_once('\n').map_or("", |(_, r)| r);
            continue;
        }
        let keyword = rest.get(..6).unwrap_or_default();
        let is_prefix = keyword.eq_ignore_ascii_case("prefix");
        if !is_prefix && !keyword.get(..4).unwrap_or_default().eq_ignore_ascii_case("base") {
            return prefixes;
        }
        let Some((declaration, after)) = rest.split_once('>') else {
            return prefixes;
        };
        if is_prefix {
            if let Some((name, iri)) = declaration[6..].split_once(':') {
                if let Some(iri) = iri.trim().strip_prefix('<') {
                    prefixes.push((name.trim(), iri));
                }
            }
        }
        rest = after;
    }
}

pub fn update(store: &Store, update: &str, mut params: Params) -> Result<Response<Body>, HttpError> {
    let default_graph_uris = params.remove_all("using-graph-uri");
    let named_graph_uris = params.remove_all("using-named-graph-uri");
    let mut prepared = functions::evaluator()
        .parse_update(update)
        .map_err(bad_request)?;
    if !default_graph_uris.is_empty() || !named_graph_uris.is_empty() {
        let default_graphs = named_nodes::<GraphName>(default_graph_uris)?;
        let named_graphs = named_nodes::<NamedOrBlankNode>(named_graph_uris)?;
        for using in prepared.using_datasets_mut() {
            if !using.is_default_dataset() {
                return Err(bad_request(
                    "using-graph-uri and using-named-graph-uri must not be used with a SPARQL UPDATE containing USING",
                ));
            }
            using.set_default_graph(default_graphs.clone());
            using.set_available_named_graphs(named_graphs.clone());
        }
    }
    prepared.on_store(store).execute().map_err(internal_server_error)?;
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .map_err(internal_server_error)
}

pub fn rdf_format(request: &Request<Body>, default: RdfFormat) -> Result<RdfFormat, HttpError> {
    negotiate(
        request,
        RdfFormat::from_media_type,
        default,
        &[("application", RdfFormat::NQuads), ("text", RdfFormat::Turtle)],
    )
}

fn results_format(request: &Request<Body>) -> Result<QueryResultsFormat, HttpError> {
    negotiate(
        request,
        QueryResultsFormat::from_media_type,
        QueryResultsFormat::Json,
        &[
            ("application", QueryResultsFormat::Json),
            ("text", QueryResultsFormat::Json),
        ],
    )
}

fn negotiate<F: Copy>(
    request: &Request<Body>,
    parse: impl Fn(&str) -> Option<F>,
    default: F,
    default_by_base: &[(&str, F)],
) -> Result<F, HttpError> {
    let header = request
        .headers()
        .get(ACCEPT)
        .map(|h| h.to_str())
        .transpose()
        .map_err(|_| bad_request("The Accept header should be a valid ASCII string"))?
        .unwrap_or_default();
    if header.trim().is_empty() {
        return Ok(default);
    }
    let mut result = None;
    let mut result_score = 0_f32;
    for mut possible in header.split(',') {
        let mut score = 1.;
        if let Some((possible_type, last_parameter)) = possible.rsplit_once(';') {
            if let Some((name, value)) = last_parameter.split_once('=') {
                if name.trim().eq_ignore_ascii_case("q") {
                    score = f32::from_str(value.trim())
                        .map_err(|_| bad_request(format!("Invalid Accept media type score: {value}")))?;
                    possible = possible_type;
                }
            }
        }
        if score <= result_score {
            continue;
        }
        let Some((base, sub)) = possible.split(';').next().unwrap_or(possible).split_once('/') else {
            continue;
        };
        let (base, sub) = (base.trim(), sub.trim());
        let format = if base == "*" && sub == "*" {
            Some(default)
        } else if sub == "*" {
            default_by_base.iter().find(|(b, _)| *b == base).map(|(_, f)| *f)
        } else {
            parse(possible.trim())
        };
        if let Some(format) = format {
            result = Some(format);
            result_score = score;
        }
    }
    // Like Fuseki, which SemApps sometimes calls with "Accept: undefined"
    Ok(result.unwrap_or(default))
}
