# TinySearch

TinySearch is a loadable TinyBus module for web search. `tinysearch-bus` is the
transport-free wire contract; `tinysearch` is the module and provider dispatch
layer. Hosts pass credentials in private module initialization configuration,
which TinyBus can refresh through reinitialization.

The bus serves `ai.tinyhumans.tinysearch.Search` at
`/ai/tinyhumans/tinysearch/Search`. `ListTools` returns currently available
model-facing declarations; `ExecuteTool` invokes a declared tool and returns
normalized results, citations, an optional answer, status, and optional provider
data. The contract version is 2.0.

## Using the library

A host that links `tinysearch` as a Rust library, rather than loading the
module, gets the same built-in providers with
`SearchService::with_builtins(config)`. The configuration is the same
`SearchConfig` the module receives; only providers it configures and enables
are offered, and calls go through the same routing and fallbacks:

```rust
let service = tinysearch::SearchService::with_builtins(config);
let response = service
    .execute_tool(tinysearch::ExecuteToolRequest {
        name: tinysearch::role_tool_name(tinysearch::Role::Search).into(),
        arguments: serde_json::json!({ "query": "rust async" }),
    })
    .await?;
```

`SearchService::with_providers` remains for hosts and tests that supply their
own provider implementations.

## Presentation

The default presentation, `roles`, exposes one generic tool per capability
role that has at least one usable provider:

| Role | Tool | Arguments | Providers (default order) |
| --- | --- | --- | --- |
| `search` | `web_search_tool` | `query`, `max_results?` (1-20), `provider?` | exa, brave, tavily, parallel, querit, seltz, searxng, tinyfish, keenable, serply, firecrawl, contextdev, gemini |
| `answer` | `web_answer_tool` | `query`, `depth?` (`quick` or `deep`), `provider?` | gemini, gemini_deep_research, exa, parallel |
| `contents` | `web_contents_tool` | `urls` (1-10), `query?`, `provider?` | exa, tavily, parallel, tinyfish, keenable, firecrawl |
| `images` | `web_image_search_tool` | `query`, `max_results?` (1-20, alias `count`), `country?` (2 letters), `provider?` | brave, searxng |

`presentation.roles` sets an ordered provider list per role; an absent or empty
list uses the default order above. The first usable provider answers. When it
fails with `insufficient_balance`, `rate_limited`, or `provider_unavailable`,
the next one is tried; `invalid_arguments` and unclassified failures stop the
call. The response carries `role` and `fallback_from`, the providers that
failed before the one that answered. An explicit `provider` argument pins the
call to that provider with no fallback; its schema enum lists the usable
providers. `depth: "deep"` prefers Gemini Deep Research, which serves only deep
answers, and falls back to the grounded answer providers; `quick` never uses it.
Parallel serves only quick answers, so a `deep` call skips it, and pinning
`provider: "parallel"` with `depth: "deep"` is rejected as invalid arguments.
When Deep Research is not usable, `deep` is still declared and is answered at
quick depth by the quick providers (Parallel included), so callers that ask for
`deep` are never rejected for it.

`images` searches for images: Brave through `brave_image_search`, SearXNG
through `searxng_search` with its `images` category. `country` reaches Brave
only. Its response lists the images under `provider_data.image_assets`
(`tinysearch_bus::IMAGE_ASSETS`), one `{image_url, source_url, title?}` entry
per image, and `results[i]` is the page image `i` appears on, so a result
without an image is never returned and a response with no image is `empty`.
The canonical renderings in `tinysearch_bus::render` print each image's URL
under its page (`Image: <url>` in text, an inline image in markdown).
Tavily's `include_images` is not used: it returns image URLs without the page
each one came from.

`tinysearch_bus::render::RenderOptions` tunes the renderings: `excerpt_chars`
and `contents_chars` set the snippet and per-page caps, and `compact_sources`
leaves out `Sources` entries that repeat a listed result (`RenderOptions::compact()`
turns on both that and a 1,500-character page cap). `render_text_with` and
`render_markdown_with` take the options; `render_text` and `render_markdown`
keep the defaults, the original output.

`all_tools` exposes every available provider tool, `one_provider` exposes one
provider's tools, and `router` exposes one `search` tool that runs the chosen
provider's first tool with Search role normalization, defaulting to the search
role's first usable provider.

## Errors

Failed `ExecuteTool` calls return a TinyBus method error. When the module can
classify the failure, the message starts with `tinysearch.<code>: `, and
`tinysearch_bus::errors::code_of` extracts the code:

| Code | Cause |
| --- | --- |
| `insufficient_balance` | HTTP 402 (or Tavily 432), or a backend insufficient-credits rejection |
| `rate_limited` | HTTP 429 |
| `provider_unavailable` | HTTP 408 or 5xx, transport failure, timeout, or an unreadable response |
| `invalid_arguments` | Arguments rejected by the schema or by the provider (HTTP 400/422) |

A direct provider requires its own credential unless it is explicitly keyless.
A backend route requires a backend credential. Search can be disabled globally.
Provider configuration includes a route, optional base URL, credential,
`max_results`, `timeout_secs`, a SearXNG `default_language`, and
`contents_max_chars`, which caps each page an Exa contents call returns
(unset asks for whole pages; at most 1,500 is kept either way).
Debug output redacts credentials.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build --all-targets --all-features
cargo test --all-features
```

The module crate is `crates/tinysearch`; its compiled `cdylib` can be loaded by
TinyBus. The contract crate is `crates/tinysearch-bus` and has no transport or
HTTP dependencies. `vendor/tinybus` is a pinned git submodule.

## Built-in providers

A provider appears only when the host configures it explicitly and enables it.
Exa and Gemini (`BACKEND_PROVIDERS`) can use `route: "backend"`,
which requires a backend credential; a backend credential alone enables
nothing. `backend.auth_mode` is `session` (Authorization bearer) or `api_key`
(`x-api-key`); only backend requests receive `x-sdk-name`. Backend responses
are unwrapped from the `{success, data}` envelope.

Exa offers `exa_search`, `exa_find_similar`, `exa_get_contents`, and
`exa_answer`. Directly, they call Exa's `/search`, `/findSimilar`, `/contents`,
and `/answer` with `x-api-key`. On the backend route they call
`/agent-integrations/exa/{search,findSimilar,contents,answer}`. The backend's
search takes only `{objective, searchQueries}`, so the backend `exa_search`
schema accepts only `query`, sent as both; the other routes forward Exa's own
request bodies. Direct `exa_search` sends `type: "lite"`, Exa's low-latency
tier, unless the caller chose a type. `lite` reads Exa's index without fetching
pages, so results with no cached copy are left out when text or highlights are
requested.

Gemini's `gemini_agentic_search` calls `generateContent` with Google Search
grounding: directly with `x-goog-api-key`, or through
`/agent-integrations/gemini/models/{model}/generate-content`, whose schema
limits `model` to the backend's allowlist (default `gemini-3.8-flash`). The
default model runs with `thinkingLevel: low`, on both routes, to keep grounded
calls fast; a different `model` keeps that model's own thinking default. The
answer joins the candidate's text parts, and citations list the grounding
chunks that `groundingSupports` reference first, then the rest.
For the Search role, the same grounded call returns deduplicated HTTP(S)
result links in grounding-support order, with the supporting text as snippets
when available. Unreferenced web chunks follow in their original order. Results
and matching citations honor `max_results` (or `limit`), then the provider's
configured count, up to 20. Search returns `empty` when grounding contains no
usable web links, even if Gemini generated answer text. Answer and the raw
`gemini_agentic_search` tool retain their synthesized answer and citations.
`gemini_deep_research` remains Answer-only and calls the direct asynchronous
Interactions API; it can be resumed with `interaction_id` when the bounded poll returns `in_progress`.
Direct Google calls never receive backend attribution or credentials.

TinyFish is bring-your-own-key only (the managed backend does not proxy it).
Every TinyFish call carries the user's key as `X-API-Key`: `tinyfish_search`
is `GET https://api.search.tinyfish.ai` (`query`, `location?`, `language?`,
`page?`), `tinyfish_fetch` is `POST https://api.fetch.tinyfish.ai` (`urls`
1-10, `format?`), and `tinyfish_agent_run` is
`POST https://agent.tinyfish.ai/v1/automation/run` (`url`, `goal`, optional
browser/proxy/vault fields), with its own 300 s timeout because a browser run
takes minutes; a `FAILED` run is a provider error. A `base_url` override
replaces the host for all three.

Parallel is bring-your-own-key only: there is no managed Parallel, so it is not
in `BACKEND_PROVIDERS`, and a `route: "backend"` entry leaves it unavailable
even with a backend credential. With `route: "direct"`, its own credential and
an optional `base_url`, it offers `parallel_search`, `parallel_extract`,
`parallel_chat`, `parallel_research`, `parallel_enrich`, and `parallel_dataset`.
Requests send `x-api-key` to Parallel's `/v1/search`, `/v1/extract`,
`/v1beta/chat/completions`, `/v1/tasks/runs`, and `/v1beta/findall/runs`.
Research and enrichment create Task runs and dataset creates a FindAll run;
they return `in_progress` with `run_id` or `findall_id` in `provider_data`.
`parallel_research_status`, `parallel_enrich_status`, and
`parallel_dataset_status` take that ID, check the run, and fetch completed
results. Every call has a bounded timeout. The search schema lists Parallel's
current modes (`turbo`, `fast`, `basic`, `advanced`). In roles mode Parallel
serves search (`query` becomes the `objective` and the single entry of
`search_queries`; `max_results` becomes `num_results`), quick answers
(`parallel_chat` with the `speed` model and the query as the user message),
and contents (`urls`, with `query` as the `objective` and `full_content` on).

Brave web, news, image, and video search, Querit search, and Tavily search and
extract use `route: "direct"` with a provider credential. Their `base_url` can
target a controlled endpoint for testing. These providers do not have managed
backend routes; unsupported routes and tool arguments are rejected.

Seltz (`seltz_search`) also requires a direct credential. It posts to
`https://api.seltz.ai/v1/search` with `x-api-key`, supports domain and date
filters plus news scope, and returns up to 20 results. Serply
(`serply_search`) also requires a direct credential. It requests Google results
from `https://api.serply.io/v1/search` with `X-Api-Key`, takes an optional
two-letter `country`, and returns up to 10 organic results. SearXNG
(`searxng_search`) is keyless and appears only when the host explicitly enables
it with a `base_url` and a direct route. It requests `/search?format=json`,
maps `web` to the `general` category, uses the configured default language,
and returns up to 50 results with their source names in `provider_data.sources`.

Keenable (`keenable_search`, `keenable_fetch`) needs no credential: once the
host enables it with a direct route, it calls Keenable's keyless
`/v1/search/public` and `/v1/fetch/public`, which are rate limited per IP. A
configured credential switches both tools to `/v1/search` and `/v1/fetch`,
sent as `X-API-Key`, for higher limits. Every request names the caller with
`X-Keenable-Title: tinysearch`, which the keyless endpoints require; it
carries no user or host identifier. Search posts the query with optional
`site`, `published_after` and `published_before` filters, returns up to 20
results with publish dates, and asks for 1,200-character snippets.
`keenable_fetch` reads each URL (1-10) as markdown from Keenable's index and
fetches a page live from the source when it is not indexed (a 404). Pages that
fail are counted in `provider_data.failed_count`; when every page fails, the
first failure's code is returned so the contents role can fall back.

Firecrawl (`firecrawl_search`, `firecrawl_scrape`) requires a direct credential,
sent as a bearer token to `https://api.firecrawl.dev`. Search posts to
`/v2/search` with the query, up to 20 results, and optional `time_range`
(`day`, `week`, `month`, `year`), two-letter `country`, `include_domains` and
`exclude_domains`. `firecrawl_scrape` posts each URL (1-10) to `/v2/scrape` for
markdown. Pages that fail are counted in `provider_data.failed_count`; when
every page fails, the first failure's code is returned so the contents role
can fall back. Every request carries `"integration": "_tinysearch"`, which
names the calling integration and no user or host.

Context.dev (`contextdev_search`) is a direct, own-key search provider. It
posts to `https://api.context.dev/v1/web/search` with bearer authentication,
the query (up to 500 characters), and 1–20 results, requesting inline
query-relevant Highlights by default. Successful passages become snippets;
when a page has no passages, its description is labelled as a description.
Partial collections are rejected rather than presented as complete.
In the generic Search role, longer queries remain available to other configured
providers; its 500-character limit applies when pinned or when it is the only
available Search provider.
Configure `providers.contextdev` with a credential to enable it. Context.dev API usage
is billed to that provider account. OpenHuman also needs a module release and
a host credentials/settings entry before users can select this provider.

Every response bounds results, citations, snippets, answers, and retained
provider metadata. Upstream error bodies are not returned or logged. Provider
base URL overrides are intended for local testing and controlled deployments.
