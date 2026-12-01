use oxigraph::model::{Literal, NamedNode, Term};
use oxigraph::sparql::SparqlEvaluator;

const MATH: &str = "http://www.w3.org/2005/xpath-functions/math#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// SPARQL evaluator with the XPath math functions, which are supported by Jena
pub fn evaluator() -> SparqlEvaluator {
    let unary: [(&str, fn(f64) -> f64); 11] = [
        ("exp", f64::exp),
        ("exp10", |x| 10_f64.powf(x)),
        ("log", f64::ln),
        ("log10", f64::log10),
        ("sqrt", f64::sqrt),
        ("sin", f64::sin),
        ("cos", f64::cos),
        ("tan", f64::tan),
        ("asin", f64::asin),
        ("acos", f64::acos),
        ("atan", f64::atan),
    ];
    let binary: [(&str, fn(f64, f64) -> f64); 2] = [("pow", f64::powf), ("atan2", f64::atan2)];

    let mut evaluator = SparqlEvaluator::new().with_custom_function(math("pi"), |args| {
        args.is_empty().then(|| double(std::f64::consts::PI))
    });
    for (name, f) in unary {
        evaluator = evaluator.with_custom_function(math(name), move |args| match args {
            [x] => Some(double(f(number(x)?))),
            _ => None,
        });
    }
    for (name, f) in binary {
        evaluator = evaluator.with_custom_function(math(name), move |args| match args {
            [x, y] => Some(double(f(number(x)?, number(y)?))),
            _ => None,
        });
    }
    evaluator
}

fn math(name: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("{MATH}{name}"))
}

fn double(value: f64) -> Term {
    Literal::from(value).into()
}

fn number(term: &Term) -> Option<f64> {
    let Term::Literal(literal) = term else {
        return None;
    };
    let datatype = literal.datatype().as_str().strip_prefix(XSD)?;
    let numeric = matches!(
        datatype,
        "double"
            | "float"
            | "decimal"
            | "integer"
            | "int"
            | "long"
            | "short"
            | "byte"
            | "nonNegativeInteger"
            | "positiveInteger"
            | "nonPositiveInteger"
            | "negativeInteger"
            | "unsignedLong"
            | "unsignedInt"
            | "unsignedShort"
            | "unsignedByte"
    );
    numeric.then(|| literal.value().parse().ok())?
}
