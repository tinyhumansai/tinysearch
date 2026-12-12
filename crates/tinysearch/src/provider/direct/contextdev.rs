//! Context.dev web search with inline, query-relevant Highlights.
use super::{Prepared, count, required_string};
use crate::{Error, ExecuteToolRequest, ProviderConfig, Result};
use reqwest::{Method, Url};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn prepare(request: &ExecuteToolRequest, key: &str) -> Result<Prepared> {
    if request.name != "contextdev_search" {
        return Err(Error::UnavailableTool(request.name.clone()));
    }
    let query = required_string(&request.arguments, "query")?;
    if query.chars().count() > 500 {
        return Err(Error::InvalidArguments);
    }
    Ok((
        Method::POST,
        "https://api.context.dev",
        "/v1/web/search".into(),
        Some(json!({
            "query":query,
            "numResults":count(&request.arguments,"max_results"),
            "highlightsOptions":{"enabled":true}
        })),
        Vec::new(),
        ("Authorization", format!("Bearer {key}")),
        Duration::from_secs(35),
    ))
}

fn invalid_response() -> Error {
    Error::ProviderUnavailable("Context.dev returned invalid search results".into())
}

/// Keeps passages only when their per-page status is successful. A description
/// is a search snippet, not evidence that the page was successfully read.
fn snippet(item: &Value) -> Result<Option<String>> {
    let description = item
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("Description: {s}"));
    let Some(highlights) = item.get("highlights").filter(|v| !v.is_null()) else {
        return Ok(description);
    };
    let code = highlights
        .get("code")
        .and_then(Value::as_str)
        .ok_or_else(invalid_response)?;
    if code != "SUCCESS" {
        return Ok(description);
    }
    let passages = highlights.get("highlights").ok_or_else(invalid_response)?;
    if passages.is_null() {
        return Ok(description);
    }
    let passages = passages.as_array().ok_or_else(invalid_response)?;
    let text = passages
        .iter()
        .map(|v| v.as_str().ok_or_else(invalid_response))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(if text.is_empty() {
        description
    } else {
        Some(text)
    })
}

/// Maps successful search hits onto the existing bounded result normalizer.
pub(super) fn unwrap(
    request: &ExecuteToolRequest,
    config: &ProviderConfig,
    value: &Value,
) -> Result<Value> {
    if value
        .get("partial")
        .is_some_and(|v| v != &Value::Bool(false))
    {
        return Err(Error::ProviderUnavailable(
            "Context.dev returned incomplete search results".into(),
        ));
    }
    let rows = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(invalid_response)?;
    let limit = request
        .arguments
        .get("max_results")
        .and_then(Value::as_u64)
        .or(config.max_results)
        .unwrap_or(5)
        .clamp(1, 20);
    let mut results = Vec::new();
    for row in rows {
        let Some(url) = row.get("url").and_then(Value::as_str).filter(|url| {
            Url::parse(url).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
            })
        }) else {
            continue;
        };
        let Some(title) = row.get("title").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        results.push(json!({"url":url,"title":title,"snippet":snippet(row)?}));
        if results.len() as u64 >= limit {
            break;
        }
    }
    if !rows.is_empty() && results.is_empty() {
        return Err(invalid_response());
    }
    Ok(json!({"results":results}))
}
