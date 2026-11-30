# TinySearch module

The `tinysearch` native module implements TinyBus ABI v1 and serves the
`ai.tinyhumans.tinysearch.Search` interface at
`/ai/tinyhumans/tinysearch/Search`.

`ListTools` returns tools available under the current configuration.
`ExecuteTool` accepts a `name` from that list and provider-specific JSON
`arguments`. Module initialization and reinitialization carry the sensitive
`SearchConfig`, including credentials; tool arguments must never carry those
credentials. Reinitialization replaces the connection and service state.

The optional `contextdev` direct provider serves Search through
`contextdev_search`. It requires its own private credential and returns
inline Context.dev Highlights through the existing results and citations
fields; it adds no wire fields or managed backend route. See the
[provider configuration](README.md#built-in-providers).

By default `ListTools` presents capability roles (`web_search_tool`,
`web_answer_tool`, `web_contents_tool`, `web_image_search_tool`), each
dispatched across an ordered provider list with fallback. Image search
results carry each image's direct URL and its source page in
`provider_data.image_assets`. Only Exa and Gemini have a managed backend
route; TinyFish, Parallel and the other keyed providers need the host to
supply the user's own provider credential. SearXNG and Keenable work without
one. Classified failures cross the bus as
`tinysearch.<code>: <message>`; see `tinysearch_bus::errors`.

The typed wire contract, version 2.0, is in `tinysearch-bus`.
