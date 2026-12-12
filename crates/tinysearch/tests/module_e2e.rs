//! Exercises the published module through `TinyBus`'s dynamic loader.
//!
//! `TINYSEARCH_TEST_MODULE` can point at the native library extracted from the
//! archive under test. Provider requests go only to a local wiremock server.

#![cfg(not(feature = "static-link"))]

use std::{
    error::Error,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use tinybus::test_support::{call, start_bus, wait_until_idle, wait_until_serving};
use tinysearch::{
    ExecuteToolRequest, ExecuteToolResponse, ListToolsResponse, SearchStatus, errors, names,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method, path},
};

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct NotifyOnDrop(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        if let Some(notified) = self.0.take() {
            let _ = notified.send(());
        }
    }
}

async fn mount_provider_fixtures(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(body_partial_json(
            serde_json::json!({"query": "fixture success"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{
                "url": "https://fixture.test/result",
                "title": "Fixture result",
                "text": "Local provider response"
            }]
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(body_partial_json(
            serde_json::json!({"query": "fixture failure"}),
        ))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(server)
        .await;
}

fn stage_artifact(
    artifact: &Path,
    archive_manifest: Option<&Path>,
    directory: &Path,
) -> Result<PathBuf, Box<dyn Error>> {
    let staged_artifact = directory.join(
        artifact
            .file_name()
            .ok_or_else(|| io::Error::other("module artifact has no filename"))?,
    );
    fs::copy(artifact, &staged_artifact)?;
    let staged_manifest = directory.join("modules.toml");
    if let Some(archive_manifest) = archive_manifest {
        fs::copy(archive_manifest, staged_manifest)?;
    } else {
        let digest = tinybus::module::sha256_file(&staged_artifact)?;
        let filename = staged_artifact
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("module artifact filename is not UTF-8"))?;
        fs::write(staged_manifest, format!("\"{filename}\" = \"{digest}\"\n"))?;
    }
    Ok(staged_artifact)
}

/// The library Cargo built for this test run. Older Cargo layouts put it in
/// the profile's `deps/` directory beside the test binary. Newer ones give
/// each build its own `build/tinysearch/<hash>/out/` directory, so builds with
/// other feature sets sit beside it and nothing tells them apart; then exactly
/// one library must be there, or `TINYSEARCH_TEST_MODULE` must name it.
fn built_library(test_dir: &Path) -> io::Result<PathBuf> {
    let beside = tinybus::test_support::artifact_path(test_dir, "tinysearch");
    if beside.is_file() {
        return Ok(beside);
    }
    let builds = test_dir
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("test executable has no build directory"))?;
    let mut found: Vec<PathBuf> = fs::read_dir(builds)?
        .flatten()
        .map(|build| tinybus::test_support::artifact_path(build.path().join("out"), "tinysearch"))
        .filter(|library| library.is_file())
        .collect();
    match found.len() {
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "TinySearch cdylib artifact not found at {}",
                beside.display()
            ),
        )),
        1 => Ok(found.remove(0)),
        _ => Err(io::Error::other(format!(
            "several TinySearch cdylib builds under {}; run `cargo clean -p tinysearch` first, \
             or set TINYSEARCH_TEST_MODULE to the library in an extracted module archive",
            builds.display()
        ))),
    }
}

fn staged_test_artifact() -> Result<(tempfile::TempDir, PathBuf), Box<dyn Error>> {
    let archive_artifact = std::env::var_os("TINYSEARCH_TEST_MODULE").map(PathBuf::from);
    let artifact = if let Some(artifact) = archive_artifact.as_ref() {
        artifact.clone()
    } else {
        let executable = std::env::current_exe()?;
        let parent = executable
            .parent()
            .ok_or_else(|| io::Error::other("test executable has no parent directory"))?;
        built_library(parent)?
    };
    if !artifact.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "TinySearch cdylib artifact not found at {}",
                artifact.display()
            ),
        )
        .into());
    }
    let archive_manifest = if archive_artifact.is_some() {
        let manifest = artifact
            .parent()
            .ok_or_else(|| io::Error::other("module artifact has no parent directory"))?
            .join("modules.toml");
        if !manifest.is_file() {
            return Err(
                io::Error::new(io::ErrorKind::NotFound, "archive modules.toml is missing").into(),
            );
        }
        Some(manifest)
    } else {
        None
    };
    // Cargo's `target/debug/deps` inherits runner ACLs on Windows and may be
    // writable by other users. TinyBus correctly refuses modules from there,
    // so stage the bytes and their pin in a private directory under HOME.
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| io::Error::other("current user's home directory is unavailable"))?;
    let staged = tempfile::Builder::new()
        .prefix("tinysearch-module-e2e-")
        .tempdir_in(home)?;
    let staged_artifact = stage_artifact(&artifact, archive_manifest.as_deref(), staged.path())?;
    Ok((staged, staged_artifact))
}

#[test]
fn archive_manifest_is_preserved_for_tinybus_validation() -> Result<(), Box<dyn Error>> {
    let archive = tempfile::tempdir()?;
    let artifact = tinybus::test_support::artifact_path(archive.path(), "tinysearch");
    fs::write(&artifact, b"module bytes")?;
    let manifest = archive.path().join("modules.toml");
    let filename = artifact
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("module artifact filename is not UTF-8"))?;
    let archive_pin = format!("\"{filename}\" = \"{}\"\n", "0".repeat(64));
    fs::write(&manifest, &archive_pin)?;

    let staged = tempfile::tempdir()?;
    stage_artifact(&artifact, Some(&manifest), staged.path())?;
    assert_eq!(
        fs::read_to_string(staged.path().join("modules.toml"))?,
        archive_pin
    );
    Ok(())
}

#[tokio::test]
async fn dropping_abort_guard_cancels_a_started_task() {
    let (started, wait_started) = tokio::sync::oneshot::channel();
    let (dropped, wait_dropped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _ = started.send(());
        let _notify = NotifyOnDrop(Some(dropped));
        std::future::pending::<()>().await;
    });
    assert!(
        matches!(wait_started.await, Ok(())),
        "task should reach the start barrier before the guard is dropped"
    );

    {
        let _abort_on_drop = AbortOnDrop(task);
    }

    assert!(
        matches!(
            tokio::time::timeout(Duration::from_secs(1), wait_dropped).await,
            Ok(Ok(()))
        ),
        "dropping the guard should cancel the pending task promptly"
    );
}

#[tokio::test]
async fn loaded_artifact_lists_and_executes_search_tools() -> Result<(), Box<dyn Error>> {
    let (_staged, staged_artifact) = staged_test_artifact()?;

    let server = MockServer::start().await;
    mount_provider_fixtures(&server).await;

    let (module_host, client, broker_task) = start_bus().await?;
    let broker_task = AbortOnDrop(broker_task);
    let config = serde_json::json!({
        "providers": {
            "exa": {
                "credential": "fixture-key",
                "base_url": server.uri()
            }
        },
        "presentation": { "roles": { "search": ["exa"] } }
    });
    let info = module_host.load_file_with_config(&staged_artifact, config)?;
    assert_eq!(info.name, "tinysearch");

    wait_until_serving(&client, names::INTERFACE, Duration::from_secs(5)).await?;

    let proxy = client.proxy(names::INTERFACE, names::OBJECT_PATH, names::INTERFACE)?;
    let listed: ListToolsResponse = call(&proxy, names::methods::LIST_TOOLS, ()).await?;
    assert!(
        listed
            .tools
            .iter()
            .any(|tool| tool.name == names::tools::WEB_SEARCH)
    );

    let succeeded: ExecuteToolResponse = call(
        &proxy,
        names::methods::EXECUTE_TOOL,
        (ExecuteToolRequest {
            name: names::tools::WEB_SEARCH.into(),
            arguments: serde_json::json!({"query": "fixture success"}),
        },),
    )
    .await?;
    assert_eq!(succeeded.status, SearchStatus::Ok);
    assert_eq!(succeeded.provider, "exa");
    assert_eq!(succeeded.results.len(), 1);
    assert_eq!(succeeded.results[0].url, "https://fixture.test/result");
    assert_eq!(
        succeeded.results[0].snippet.as_deref(),
        Some("Local provider response")
    );

    let failed = call::<ExecuteToolResponse, _>(
        &proxy,
        names::methods::EXECUTE_TOOL,
        (ExecuteToolRequest {
            name: names::tools::WEB_SEARCH.into(),
            arguments: serde_json::json!({"query": "fixture failure"}),
        },),
    )
    .await;
    let failed = match failed {
        Ok(response) => return Err(format!("unexpected successful response: {response:?}").into()),
        Err(error) => error,
    };
    assert_eq!(
        errors::code_of(&failed.to_string()),
        Some(errors::UNAVAILABLE)
    );
    server.verify().await;
    wait_until_idle(&module_host, "tinysearch", Duration::from_secs(5)).await?;

    drop(broker_task);
    Ok(())
}

#[tokio::test]
async fn loaded_artifact_executes_contextdev_with_inline_highlights() -> Result<(), Box<dyn Error>>
{
    let (_staged, artifact) = staged_test_artifact()?;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/web/search"))
        .and(body_partial_json(serde_json::json!({
            "query":"rust async","numResults":1,
            "highlightsOptions":{"enabled":true}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results":[{"url":"https://rust.test","title":"",
                "highlights":{"code":"SUCCESS","highlights":["Native module passage"]}}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let (host, client, broker) = start_bus().await?;
    let _broker = AbortOnDrop(broker);
    host.load_file_with_config(
        &artifact,
        serde_json::json!({
            "providers":{"contextdev":{"credential":"fixture-key","base_url":server.uri()}}
        }),
    )?;
    wait_until_serving(&client, names::INTERFACE, Duration::from_secs(5)).await?;
    let proxy = client.proxy(names::INTERFACE, names::OBJECT_PATH, names::INTERFACE)?;
    let listed: ListToolsResponse = call(&proxy, names::methods::LIST_TOOLS, ()).await?;
    assert_eq!(listed.tools.len(), 1);
    let response: ExecuteToolResponse = call(
        &proxy,
        names::methods::EXECUTE_TOOL,
        (ExecuteToolRequest {
            name: names::tools::WEB_SEARCH.into(),
            arguments: serde_json::json!({"query":"rust async","max_results":1}),
        },),
    )
    .await?;
    assert_eq!(response.provider, "contextdev");
    assert_eq!(response.role, Some(tinysearch::Role::Search));
    assert_eq!(response.results[0].title, "");
    assert_eq!(
        response.results[0].snippet.as_deref(),
        Some("Native module passage")
    );
    assert_eq!(response.citations[0].url, "https://rust.test");
    server.verify().await;
    wait_until_idle(&host, "tinysearch", Duration::from_secs(5)).await?;
    Ok(())
}
