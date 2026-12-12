//! Direct provider request mappings and bounded HTTP transport.
use super::{direct_url, normalize, required_string};
use crate::{
    Error, ExecuteToolRequest, ExecuteToolResponse, ProviderConfig, ProviderRoute, Result,
};
use reqwest::{Client, Method};
use serde_json::Value;
use std::time::Duration;

mod brave;
mod contextdev;
mod exa;
mod firecrawl;
mod keenable;
#[cfg(test)]
mod migration_tests;
mod parallel;
mod querit;
mod searxng;
mod seltz;
mod serply;
mod tavily;
mod tinyfish;

pub(super) async fn run(
    client: &Client,
    provider: &str,
    config: &ProviderConfig,
    request: &ExecuteToolRequest,
) -> Result<ExecuteToolResponse> {
    if config.route != ProviderRoute::Direct {
        return Err(Error::Provider(
            "this provider requires a direct route".into(),
        ));
    }
    if provider == "searxng" {
        return searxng::run(client, config, request).await;
    }
    // Keenable works without a key, so it skips the credential check below.
    if provider == "keenable" {
        return keenable::run(client, config, request).await;
    }
    if provider == "parallel" {
        return parallel::run(client, config, request).await;
    }
    let key = config
        .credential
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Error::Provider("provider credential unavailable".into()))?;
    if provider == "firecrawl" {
        return firecrawl::run(client, config, key, request).await;
    }
    let (method, default_base, path, body, params, header, timeout) =
        prepare(provider, config, request, key)?;
    // A synchronous TinyFish browser run takes minutes; the host's search
    // timeout (seconds) would cut every run short, so it keeps its own.
    let long_run = request.name == "tinyfish_agent_run";
    let send_config = if long_run {
        &ProviderConfig {
            timeout_secs: None,
            ..config.clone()
        }
    } else {
        config
    };
    let value = send(
        client,
        send_config,
        (method, default_base, path, body, params, header, timeout),
    )
    .await?;
    // The agent API reports `COMPLETED` / `FAILED`; compare case-insensitively.
    if provider == "tinyfish"
        && super::status_state(&value).is_some_and(|state| {
            matches!(
                state.to_ascii_lowercase().as_str(),
                "failed" | "cancelled" | "error"
            )
        })
    {
        return Err(Error::Provider("provider task failed".into()));
    }
    normalize_response(provider, config, request, value)
}

async fn send(client: &Client, config: &ProviderConfig, prepared: Prepared) -> Result<Value> {
    let (method, default_base, path, body, params, header, timeout) = prepared;
    let url = direct_url(config.base_url.as_deref(), default_base, &path)?;
    let mut builder = client
        .request(method, url)
        .timeout(configured_timeout(config, timeout))
        .header(reqwest::header::ACCEPT, "application/json")
        .header(header.0, header.1);
    if let Some(body) = body {
        builder = builder.json(&body);
    }
    if !params.is_empty() {
        builder = builder.query(&params);
    }
    let response = builder.send().await.map_err(super::http::transport_error)?;
    super::http::read_json(response).await
}

/// The Exa API path and body for an Exa tool, shared by the direct and
/// managed backend routes.
pub(super) fn exa_body(request: &ExecuteToolRequest) -> Result<(&'static str, Value)> {
    exa::exa_body(request)
}

fn normalize_response(
    provider: &str,
    config: &ProviderConfig,
    request: &ExecuteToolRequest,
    value: Value,
) -> Result<ExecuteToolResponse> {
    let value = match provider {
        "brave" => brave::unwrap(request, &value),
        "contextdev" => contextdev::unwrap(request, config, &value)?,
        "querit" => querit::unwrap(&value)?,
        "serply" => serply::unwrap(request, &value),
        "tavily" => tavily::unwrap(request, value)?,
        "seltz" => seltz::unwrap(
            &value,
            request
                .arguments
                .get("max_results")
                .and_then(Value::as_u64)
                .or(config.max_results)
                .unwrap_or(5)
                .clamp(1, 20)
                .try_into()
                .unwrap_or(20),
        ),
        _ => value,
    };
    let mut result = normalize(provider, &request.name, &value);
    if request.name == "brave_image_search" {
        let assets: Vec<Value> = value
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(super::MAX_RESULTS)
            .filter_map(|item| {
                image_asset(
                    item.get("url")?.as_str()?,
                    item.pointer("/properties/url")?.as_str()?,
                    item.get("title").and_then(Value::as_str),
                )
            })
            .collect();
        if !assets.is_empty() {
            result
                .provider_data
                .get_or_insert_with(|| serde_json::json!({}))[tinysearch_bus::IMAGE_ASSETS] =
                Value::Array(assets);
        }
    }
    Ok(result)
}

/// One [`IMAGE_ASSETS`](tinysearch_bus::IMAGE_ASSETS) entry, or `None` when
/// either URL is empty. Both URLs and the title are clipped like results.
fn image_asset(source_url: &str, image_url: &str, title: Option<&str>) -> Option<Value> {
    let source_url = source_url.trim();
    let image_url = image_url.trim();
    if source_url.is_empty() || image_url.is_empty() {
        return None;
    }
    let mut asset = serde_json::json!({
        "source_url":source_url.chars().take(2048).collect::<String>(),
        "image_url":image_url.chars().take(2048).collect::<String>()
    });
    if let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) {
        asset["title"] = Value::from(title.chars().take(300).collect::<String>());
    }
    Some(asset)
}

/// Adds the configured per-page cap to an Exa contents call that set none.
///
/// The cap rides in the call's `max_characters` argument, which
/// [`exa_body`] turns into Exa's `text.maxCharacters`. A cap above what
/// normalization keeps per page is lowered to that bound.
pub(super) fn apply_contents_cap(config: &ProviderConfig, request: &mut ExecuteToolRequest) {
    if request.name == "exa_get_contents"
        && request.arguments.get("max_characters").is_none()
        && let Some(cap) = config.contents_max_chars
        && let Some(args) = request.arguments.as_object_mut()
    {
        let bound = u64::try_from(super::MAX_PAGE_CHARS).unwrap_or(u64::MAX);
        args.insert("max_characters".into(), Value::from(cap.clamp(1, bound)));
    }
}

pub(super) fn prepare(
    provider: &str,
    config: &ProviderConfig,
    request: &ExecuteToolRequest,
    key: &str,
) -> Result<Prepared> {
    let mut request = request.clone();
    apply_contents_cap(config, &mut request);
    let count_field = if provider == "brave" {
        "count"
    } else {
        "max_results"
    };
    if request.arguments.get(count_field).is_none()
        && !(provider == "querit" && request.arguments.get("count").is_some())
        && let Some(default_count) = config.max_results
        && let Some(args) = request.arguments.as_object_mut()
    {
        args.insert(count_field.into(), Value::from(default_count.clamp(1, 20)));
    }
    match provider {
        "exa" => exa::prepare(&request, key),
        "brave" => brave::prepare(&request, key),
        "contextdev" => contextdev::prepare(&request, key),
        "querit" => querit::prepare(&request, key),
        "tavily" => tavily::prepare(&request, key),
        "seltz" => seltz::prepare(&request, key),
        "serply" => serply::prepare(&request, key),
        "tinyfish" => tinyfish::prepare(&request, key),
        _ => Err(Error::UnavailableProvider(provider.into())),
    }
}

pub(super) fn configured_timeout(config: &ProviderConfig, default: Duration) -> Duration {
    config
        .timeout_secs
        .map_or(default, |seconds| Duration::from_secs(seconds.max(1)))
}

type Prepared = (
    Method,
    &'static str,
    String,
    Option<Value>,
    Vec<(&'static str, String)>,
    (&'static str, String),
    Duration,
);
fn count(args: &Value, field: &str) -> u64 {
    args.get(field)
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 20)
}
fn urls(args: &Value) -> Result<Value> {
    let items = args
        .get("urls")
        .and_then(Value::as_array)
        .ok_or(Error::InvalidArguments)?;
    if items.is_empty()
        || items.len() > 20
        || items
            .iter()
            .any(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Err(Error::InvalidArguments);
    }
    Ok(Value::Array(items.clone()))
}
