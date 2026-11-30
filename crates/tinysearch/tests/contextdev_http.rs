//! Context.dev through the public host API and a real local HTTP server.
use serde_json::{Value, json};
use std::time::Duration;
use tinysearch::{
    Error, ExecuteToolRequest, ExecuteToolResponse, PresentationMode, ProviderConfig,
    ProviderRoute, Role, SearchConfig, SearchService, SearchStatus, errors,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;
const KEY: &str = "context-fixture-secret-'\\\"-canary";

fn configuration(base: &str) -> SearchConfig {
    let mut config = SearchConfig::default();
    config.providers.insert(
        "contextdev".into(),
        ProviderConfig {
            credential: Some(KEY.into()),
            base_url: Some(base.into()),
            ..ProviderConfig::default()
        },
    );
    config.presentation.mode = PresentationMode::AllTools;
    config
}

fn request(arguments: Value) -> ExecuteToolRequest {
    ExecuteToolRequest {
        name: "contextdev_search".into(),
        arguments,
    }
}

fn hit(url: &str) -> Value {
    json!({"url":url,"title":"Rust documentation","description":"Description fallback",
        "highlights":{"code":"SUCCESS","highlights":["First relevant passage.","Second passage."]}})
}

async fn fixture(body: Value, arguments: Value) -> TestResult<(ExecuteToolResponse, Value)> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/web/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(1)
        .mount(&server)
        .await;
    let response = SearchService::with_builtins(configuration(&server.uri()))
        .execute_tool(request(arguments))
        .await?;
    let requests = server
        .received_requests()
        .await
        .ok_or("request recording unavailable")?;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert!(!requests[0].headers.contains_key("x-sdk-name"));
    let sent = serde_json::from_slice(&requests[0].body)?;
    server.verify().await;
    Ok((response, sent))
}

#[test]
fn contextdev_is_optional_keyed_direct_and_search_only() -> TestResult<()> {
    assert_eq!(
        SearchService::with_builtins(SearchConfig::default())
            .list_tools()
            .tools
            .len(),
        0
    );
    let configured = configuration("http://127.0.0.1:1");
    assert!(!format!("{configured:?}").contains(KEY));
    let service = SearchService::with_builtins(configured.clone());
    let tools = service.list_tools().tools;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "contextdev_search");
    assert_eq!(tools[0].parameters["properties"]["query"]["maxLength"], 500);
    assert_eq!(tinysearch::provider_roles("contextdev"), [Role::Search]);
    assert_eq!(
        tinysearch_bus::labels::provider_label("contextdev"),
        "Context.dev"
    );
    for missing in [None, Some(String::new()), Some("  ".into())] {
        let mut config = configured.clone();
        config
            .providers
            .get_mut("contextdev")
            .ok_or("provider missing")?
            .credential = missing;
        assert_eq!(
            SearchService::with_builtins(config)
                .list_tools()
                .tools
                .len(),
            0
        );
    }
    let mut backend = configured.clone();
    backend.backend.credential = Some("backend-key".into());
    backend
        .providers
        .get_mut("contextdev")
        .ok_or("provider missing")?
        .route = ProviderRoute::Backend;
    assert_eq!(
        SearchService::with_builtins(backend)
            .list_tools()
            .tools
            .len(),
        0
    );
    let mut disabled = configured.clone();
    disabled
        .providers
        .get_mut("contextdev")
        .ok_or("provider missing")?
        .enabled = false;
    assert_eq!(
        SearchService::with_builtins(disabled)
            .list_tools()
            .tools
            .len(),
        0
    );
    let mut off = configured;
    off.enabled = false;
    assert_eq!(
        SearchService::with_builtins(off).list_tools().tools.len(),
        0
    );
    Ok(())
}

#[tokio::test]
async fn search_requests_highlights_and_preserves_sources_and_limits() -> TestResult<()> {
    for count in [1, 3, 20] {
        let (response, sent) = fixture(
            json!({"results":[hit("https://rust.test")]}),
            json!({"query":"Rust async","max_results":count}),
        )
        .await?;
        assert_eq!(
            sent,
            json!({"query":"Rust async","numResults":count,
            "highlightsOptions":{"enabled":true}})
        );
        assert_eq!(response.provider, "contextdev");
        assert_eq!(response.status, SearchStatus::Ok);
        assert_eq!(response.results[0].url, "https://rust.test");
        assert_eq!(
            response.results[0].snippet.as_deref(),
            Some("First relevant passage.\nSecond passage.")
        );
        assert_eq!(response.citations[0].url, "https://rust.test");
        assert_eq!(response.answer, None);
    }
    for query in ["x".repeat(500), "🧭".repeat(500)] {
        fixture(json!({"results":[]}), json!({"query":query})).await?;
    }
    let (response, sent) = fixture(json!({"results":[]}), json!({"query":"rust"})).await?;
    assert_eq!(sent["numResults"], 5);
    assert_eq!(response.status, SearchStatus::Empty);
    Ok(())
}

#[tokio::test]
async fn configured_count_and_overfull_payload_are_bounded() -> TestResult<()> {
    let server = MockServer::start().await;
    Mock::given(path("/v1/web/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results":[
            hit("https://one.test"),hit("https://two.test"),hit("https://three.test")]})))
        .mount(&server)
        .await;
    for count in [0, 1, 2, 100] {
        let mut config = configuration(&server.uri());
        config
            .providers
            .get_mut("contextdev")
            .ok_or("provider missing")?
            .max_results = Some(count);
        let response = SearchService::with_builtins(config)
            .execute_tool(request(json!({"query":"rust"})))
            .await?;
        assert_eq!(response.results.len(), usize::try_from(count.clamp(1, 3))?);
        let requests = server.received_requests().await.ok_or("requests missing")?;
        let sent: Value = serde_json::from_slice(&requests.last().ok_or("request missing")?.body)?;
        assert_eq!(sent["numResults"], count.clamp(1, 20));
    }
    Ok(())
}

#[tokio::test]
async fn invalid_arguments_fail_without_http() -> TestResult<()> {
    let server = MockServer::start().await;
    let mut config = configuration(&server.uri());
    config.presentation.mode = PresentationMode::Roles;
    let service = SearchService::with_builtins(config);
    let direct = SearchService::with_builtins(configuration(&server.uri()));
    for arguments in [
        json!({}),
        json!({"query":""}),
        json!({"query":" "}),
        json!({"query":42}),
        json!({"query":"x".repeat(501)}),
        json!({"query":"🧭".repeat(501)}),
        json!({"query":"rust","max_results":0}),
        json!({"query":"rust","max_results":21}),
        json!({"query":"rust","max_results":"2"}),
        json!({"query":"rust","unexpected":true}),
    ] {
        assert!(
            direct
                .execute_tool(request(arguments.clone()))
                .await
                .is_err()
        );
        assert!(
            service
                .execute_tool(ExecuteToolRequest {
                    name: "web_search_tool".into(),
                    arguments
                })
                .await
                .is_err()
        );
    }
    assert!(
        direct
            .execute_tool(ExecuteToolRequest {
                name: "contextdev_other".into(),
                arguments: json!({"query":"rust"})
            })
            .await
            .is_err()
    );
    assert!(
        server
            .received_requests()
            .await
            .ok_or("requests missing")?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn only_successful_nonempty_highlights_become_passages() -> TestResult<()> {
    for highlights in [
        Value::Null,
        json!({"code":"SUCCESS","highlights":null}),
        json!({"code":"SUCCESS","highlights":[]}),
        json!({"code":"SUCCESS","highlights":[" "]}),
        json!({"code":"WEBSITE_NOT_FOUND","highlights":["Must not be used"]}),
        json!({"code":"TIMEOUT","highlights":["Must not be used"]}),
        json!({"code":"FUTURE_CODE","highlights":["Must not be used"]}),
    ] {
        let mut result = hit("https://rust.test");
        result["highlights"] = highlights;
        let (response, _) = fixture(json!({"results":[result]}), json!({"query":"rust"})).await?;
        assert_eq!(
            response.results[0].snippet.as_deref(),
            Some("Description: Description fallback")
        );
    }
    let mut result = hit("https://rust.test");
    result
        .as_object_mut()
        .ok_or("row missing")?
        .remove("highlights");
    result
        .as_object_mut()
        .ok_or("row missing")?
        .remove("description");
    let (response, _) = fixture(json!({"results":[result]}), json!({"query":"rust"})).await?;
    assert_eq!(response.results[0].snippet, None);
    Ok(())
}

#[tokio::test]
async fn unusable_rows_are_skipped_before_trimming() -> TestResult<()> {
    let mut rows = vec![
        json!({"url":"javascript:alert(1)","title":"Bad"}),
        json!({"url":"file:///tmp/secret","title":"Bad"}),
        json!({"url":"https://user:password@example.test","title":"Bad"}),
        json!({"url":"","title":"Bad"}),
        json!({"url":"https://no-title.test"}),
        Value::Null,
    ];
    rows.push(hit("HTTPS://rust.test"));
    rows.push(hit("https://extra.test"));
    let (response, _) = fixture(
        json!({"results":rows}),
        json!({"query":"rust","max_results":1}),
    )
    .await?;
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].url, "HTTPS://rust.test");
    assert_eq!(response.citations.len(), 1);
    Ok(())
}

#[tokio::test]
async fn empty_titles_keep_successful_passages_and_source_links() -> TestResult<()> {
    for title in ["", "   "] {
        let mut row = hit("https://untitled.test");
        row["title"] = json!(title);
        let (response, _) = fixture(json!({"results":[row]}), json!({"query":"rust"})).await?;
        assert_eq!(response.status, SearchStatus::Ok);
        assert_eq!(response.results.len(), 1);
        assert_eq!(response.results[0].title, "");
        assert_eq!(
            response.results[0].snippet.as_deref(),
            Some("First relevant passage.\nSecond passage.")
        );
        assert_eq!(response.citations[0].url, "https://untitled.test");
        let rendered = tinysearch_bus::render::render_markdown(&response, "rust", 1);
        assert!(rendered.contains("[Untitled](https://untitled.test)"));
    }
    Ok(())
}

#[tokio::test]
async fn malformed_and_all_unusable_payloads_are_not_successful_empty() -> TestResult<()> {
    let server = MockServer::start().await;
    for body in [
        json!({}),
        json!({"results":null}),
        json!({"results":{}}),
        json!({"results":[{"url":"file:///tmp/secret","title":"Bad"}]}),
        json!({"results":[{"url":"https://bad.test","title":42}]}),
        json!({"results":[{"url":"https://bad.test","title":"Bad","highlights":{"code":42,"highlights":[]}}]}),
        json!({"results":[{"url":"https://bad.test","title":"Bad","highlights":{"code":"SUCCESS","highlights":"bad"}}]}),
        json!({"results":[{"url":"https://bad.test","title":"Bad","highlights":{"code":"SUCCESS","highlights":[42]}}]}),
        json!({"partial":null,"results":[]}),
        json!({"partial":"true","results":[]}),
        json!({"partial":true,"results":[]}),
        json!({"partial":true,"results":[hit("https://rust.test")]}),
    ] {
        Mock::given(path("/v1/web/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let error = SearchService::with_builtins(configuration(&server.uri()))
            .execute_tool(request(json!({"query":"rust"})))
            .await
            .err()
            .ok_or("malformed response succeeded")?;
        assert_eq!(error.code(), Some(errors::UNAVAILABLE));
        server.reset().await;
    }
    Ok(())
}

#[tokio::test]
async fn highlights_are_bounded() -> TestResult<()> {
    let mut result = hit("https://rust.test");
    result["highlights"]["highlights"] = json!(["x".repeat(5000)]);
    let (response, _) = fixture(json!({"results":[result]}), json!({"query":"rust"})).await?;
    assert_eq!(
        response.results[0]
            .snippet
            .as_ref()
            .ok_or("snippet missing")?
            .chars()
            .count(),
        1200
    );
    Ok(())
}

#[tokio::test]
async fn http_failures_never_expose_credentials_or_error_bodies() -> TestResult<()> {
    let server = MockServer::start().await;
    for (status, code) in [
        (400, errors::INVALID_ARGUMENTS),
        (401, errors::PROVIDER_UNAUTHORIZED),
        (402, errors::INSUFFICIENT_BALANCE),
        (403, errors::PROVIDER_UNAUTHORIZED),
        (429, errors::RATE_LIMITED),
        (500, errors::UNAVAILABLE),
        (503, errors::UNAVAILABLE),
    ] {
        Mock::given(path("/v1/web/search"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"message":KEY,"details":"provider-private-payload"})),
            )
            .mount(&server)
            .await;
        let error = SearchService::with_builtins(configuration(&server.uri()))
            .execute_tool(request(json!({"query":"rust"})))
            .await
            .err()
            .ok_or("HTTP failure succeeded")?;
        assert_eq!(error.code(), Some(code));
        assert!(!format!("{error:?} {error} {}", error.bus_message()).contains(KEY));
        assert!(!format!("{error:?}").contains("provider-private-payload"));
        assert!(std::error::Error::source(&error).is_none());
        server.reset().await;
    }
    Ok(())
}

#[tokio::test]
async fn malformed_oversized_redirect_transport_and_timeout_are_safe() -> TestResult<()> {
    let server = MockServer::start().await;
    let target = MockServer::start().await;
    for template in [
        ResponseTemplate::new(200).set_body_string("not-json"),
        ResponseTemplate::new(200).set_body_string("x".repeat(2_000_001)),
        ResponseTemplate::new(302).insert_header("location", target.uri()),
    ] {
        Mock::given(path("/v1/web/search"))
            .respond_with(template)
            .mount(&server)
            .await;
        assert!(
            SearchService::with_builtins(configuration(&server.uri()))
                .execute_tool(request(json!({"query":"rust"})))
                .await
                .is_err()
        );
        server.reset().await;
    }
    assert!(
        target
            .received_requests()
            .await
            .ok_or("requests missing")?
            .is_empty()
    );
    Mock::given(path("/v1/web/search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(2))
                .set_body_json(json!({"results":[]})),
        )
        .mount(&server)
        .await;
    let mut config = configuration(&server.uri());
    config
        .providers
        .get_mut("contextdev")
        .ok_or("provider missing")?
        .timeout_secs = Some(1);
    let error = SearchService::with_builtins(config)
        .execute_tool(request(json!({"query":"rust"})))
        .await
        .err()
        .ok_or("timeout succeeded")?;
    assert_eq!(error.code(), Some(errors::UNAVAILABLE));
    let error = SearchService::with_builtins(configuration("http://127.0.0.1:1"))
        .execute_tool(request(json!({"query":"rust"})))
        .await
        .err()
        .ok_or("transport succeeded")?;
    assert_eq!(error.code(), Some(errors::UNAVAILABLE));
    Ok(())
}

#[tokio::test]
async fn malformed_credential_is_safe_and_never_sent() -> TestResult<()> {
    let server = MockServer::start().await;
    for key in ["invalid\nsecret"] {
        let mut config = configuration(&server.uri());
        config
            .providers
            .get_mut("contextdev")
            .ok_or("provider missing")?
            .credential = Some(key.into());
        let error = SearchService::with_builtins(config)
            .execute_tool(request(json!({"query":"rust"})))
            .await
            .err()
            .ok_or("invalid header succeeded")?;
        assert_eq!(error.code(), Some(errors::UNAVAILABLE));
        assert!(!format!("{error:?} {error}").contains(key));
        assert!(std::error::Error::source(&error).is_none());
    }
    assert!(
        server
            .received_requests()
            .await
            .ok_or("requests missing")?
            .is_empty()
    );
    Mock::given(path("/v1/web/search"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let mut config = configuration(&server.uri());
    config
        .providers
        .get_mut("contextdev")
        .ok_or("provider missing")?
        .credential = Some("invalid-🧭-secret".into());
    let error = SearchService::with_builtins(config)
        .execute_tool(request(json!({"query":"rust"})))
        .await
        .err()
        .ok_or("invalid credential succeeded")?;
    assert!(matches!(
        error.code(),
        Some(errors::UNAVAILABLE | errors::PROVIDER_UNAUTHORIZED)
    ));
    assert!(!format!("{error:?} {error}").contains("invalid-🧭-secret"));
    assert!(std::error::Error::source(&error).is_none());
    Ok(())
}

#[tokio::test]
async fn cancellation_and_body_timeout_close_the_http_peer() -> TestResult<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for cancel in [true, false] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let (started, ready) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut received = Vec::new();
            let mut buffer = [0_u8; 8192];
            while !received.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut buffer).await?;
                if read == 0 {
                    return Ok::<_, std::io::Error>(false);
                }
                received.extend_from_slice(&buffer[..read]);
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n").await?;
            let _ = started.send(());
            let closed = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if stream.read(&mut buffer).await? == 0 {
                        return Ok::<_, std::io::Error>(true);
                    }
                }
            })
            .await;
            Ok(matches!(closed, Ok(Ok(true))))
        });
        let mut config = configuration(&base);
        config
            .providers
            .get_mut("contextdev")
            .ok_or("provider missing")?
            .timeout_secs = Some(1);
        let worker = tokio::spawn(async move {
            SearchService::with_builtins(config)
                .execute_tool(request(json!({"query":"rust"})))
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), ready).await??;
        if cancel {
            worker.abort();
            assert!(worker.await.is_err_and(|e| e.is_cancelled()));
        } else {
            let error = worker.await?.err().ok_or("incomplete body succeeded")?;
            assert_eq!(error.code(), Some(errors::UNAVAILABLE));
            assert!(!format!("{error:?}").contains(KEY));
        }
        assert!(
            peer.await??,
            "cancelled request should close its response socket"
        );
    }
    Ok(())
}

#[tokio::test]
async fn search_role_uses_native_fallback_and_explicit_provider_pinning() -> TestResult<()> {
    let server = MockServer::start().await;
    Mock::given(path("/v1/web/search"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    Mock::given(path("/search")).respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "results":[{"url":"https://fallback.test","title":"Fallback","content":"Native fallback"}]}))).mount(&server).await;
    let mut config = configuration(&server.uri());
    config.presentation.mode = PresentationMode::Roles;
    config
        .presentation
        .roles
        .insert(Role::Search, vec!["contextdev".into(), "tavily".into()]);
    config.providers.insert(
        "tavily".into(),
        ProviderConfig {
            credential: Some("tavily-fixture".into()),
            base_url: Some(server.uri()),
            ..ProviderConfig::default()
        },
    );
    let service = SearchService::with_builtins(config);
    let response = service
        .execute_tool(ExecuteToolRequest {
            name: "web_search_tool".into(),
            arguments: json!({"query":"rust"}),
        })
        .await?;
    assert_eq!(response.provider, "tavily");
    assert_eq!(response.fallback_from, ["contextdev"]);
    let error = service
        .execute_tool(ExecuteToolRequest {
            name: "web_search_tool".into(),
            arguments: json!({"query":"rust","provider":"contextdev"}),
        })
        .await
        .err()
        .ok_or("pinned call fell back")?;
    assert_eq!(error, Error::RateLimited);
    Ok(())
}

#[tokio::test]
async fn long_generic_queries_can_use_another_configured_provider() -> TestResult<()> {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"url":"https://tavily.test","title":"Tavily","content":"Other provider"}]
        })))
        .mount(&server)
        .await;
    let mut config = configuration(&server.uri());
    config.presentation.mode = PresentationMode::Roles;
    config
        .presentation
        .roles
        .insert(Role::Search, vec!["contextdev".into(), "tavily".into()]);
    config.providers.insert(
        "tavily".into(),
        ProviderConfig {
            credential: Some("tavily-fixture".into()),
            base_url: Some(server.uri()),
            ..ProviderConfig::default()
        },
    );
    let service = SearchService::with_builtins(config.clone());
    for query in ["x".repeat(501), "🧭".repeat(501)] {
        let response = service
            .execute_tool(ExecuteToolRequest {
                name: "web_search_tool".into(),
                arguments: json!({"query":query}),
            })
            .await?;
        assert_eq!(response.provider, "tavily");
        assert_eq!(response.fallback_from.len(), 0);
        let error = service
            .execute_tool(ExecuteToolRequest {
                name: "web_search_tool".into(),
                arguments: json!({"query":query,"provider":"contextdev"}),
            })
            .await
            .err()
            .ok_or("pinned overlong query succeeded")?;
        assert_eq!(error, Error::InvalidArguments);
    }
    let requests = server
        .received_requests()
        .await
        .ok_or("requests unavailable")?;
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r.url.path() == "/search"));
    for sent in requests {
        let body: Value = serde_json::from_slice(&sent.body)?;
        assert_eq!(
            body["query"]
                .as_str()
                .ok_or("query missing")?
                .chars()
                .count(),
            501
        );
    }
    config.providers.remove("tavily");
    let error = SearchService::with_builtins(config)
        .execute_tool(ExecuteToolRequest {
            name: "web_search_tool".into(),
            arguments: json!({"query":"x".repeat(501)}),
        })
        .await
        .err()
        .ok_or("only overlong provider succeeded")?;
    assert_eq!(error, Error::InvalidArguments);
    Ok(())
}
