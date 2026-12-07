//! Conditions on what earlier steps reported.
//!
//! A condition is data, not code: tests on a value, joined with `all`,
//! `any` and `not`. A test names a value as `<node>.<field>`, where field
//! is one of the node's outputs or `outcome`, the edge its last run took.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How a test compares the value it names with its own.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Eq,
    Ne,
    Gt,
    Lt,
    /// The value is one of a list.
    In,
    /// The step reported the value at all.
    Exists,
}

/// One comparison.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Test {
    pub path: String,
    pub op: Op,
    #[serde(default)]
    pub value: Value,
}

impl Test {
    /// The node and the field the test reads.
    pub fn target(&self) -> Option<(&str, &str)> {
        self.path.split_once('.')
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Predicate {
    All(Vec<Self>),
    Any(Vec<Self>),
    Not(Box<Self>),
    Test(Test),
}

impl Predicate {
    /// Whether it holds, reading values with `lookup(node, field)`.
    pub fn holds(&self, lookup: &impl Fn(&str, &str) -> Option<Value>) -> bool {
        match self {
            Self::All(all) => all.iter().all(|p| p.holds(lookup)),
            Self::Any(any) => any.iter().any(|p| p.holds(lookup)),
            Self::Not(p) => !p.holds(lookup),
            Self::Test(t) => {
                let actual = t.target().and_then(|(node, field)| lookup(node, field));
                compare(t.op, actual.as_ref(), &t.value)
            }
        }
    }

    /// Every test inside, depth first.
    pub fn tests(&self) -> Vec<&Test> {
        match self {
            Self::All(ps) | Self::Any(ps) => ps.iter().flat_map(Self::tests).collect(),
            Self::Not(p) => p.tests(),
            Self::Test(t) => vec![t],
        }
    }
}

fn compare(op: Op, actual: Option<&Value>, expected: &Value) -> bool {
    let Some(actual) = actual else {
        return op == Op::Ne;
    };
    match op {
        Op::Exists => !actual.is_null(),
        Op::Eq => loose_eq(actual, expected),
        Op::Ne => !loose_eq(actual, expected),
        Op::Gt => number(actual)
            .zip(number(expected))
            .is_some_and(|(a, b)| a > b),
        Op::Lt => number(actual)
            .zip(number(expected))
            .is_some_and(|(a, b)| a < b),
        Op::In => expected
            .as_array()
            .is_some_and(|list| list.iter().any(|v| loose_eq(actual, v))),
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Equal as JSON, or as numbers, or as text ignoring case: an agent may
/// write `"true"` where the condition says `true`.
fn loose_eq(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    if let (Some(x), Some(y)) = (number(a), number(b)) {
        return (x - y).abs() < f64::EPSILON;
    }
    text(a).eq_ignore_ascii_case(&text(b))
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_owned(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lookup(node: &str, field: &str) -> Option<Value> {
        match (node, field) {
            ("checks", "passed") => Some(json!(true)),
            ("review", "verdict") => Some(json!("Approve")),
            ("review", "score") => Some(json!("7")),
            _ => None,
        }
    }

    fn parse(v: Value) -> Predicate {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn compares_loosely_and_combines() {
        let p = parse(json!({"all": [
            {"test": {"path": "checks.passed", "op": "eq", "value": "true"}},
            {"test": {"path": "review.verdict", "op": "in", "value": ["approve", "merge"]}},
            {"test": {"path": "review.score", "op": "gt", "value": 5}},
            {"not": {"test": {"path": "review.missing", "op": "exists"}}}
        ]}));
        assert!(p.holds(&lookup));
        assert_eq!(p.tests().len(), 4);
        let q = parse(json!({"any": [
            {"test": {"path": "review.score", "op": "lt", "value": 5}},
            {"test": {"path": "nothing", "op": "eq", "value": 1}}
        ]}));
        assert!(!q.holds(&lookup));
    }

    #[test]
    fn a_missing_value_is_only_not_equal() {
        let ne = parse(json!({"test": {"path": "x.y", "op": "ne", "value": 1}}));
        let eq = parse(json!({"test": {"path": "x.y", "op": "eq", "value": null}}));
        assert!(ne.holds(&lookup));
        assert!(!eq.holds(&lookup));
    }
}
