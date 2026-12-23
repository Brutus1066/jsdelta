# jsdelta

[![RepoShine 96/100](https://img.shields.io/badge/RepoShine-96%2F100-0b6e7a)](https://kindware.dev/reposhine/?repo=Brutus1066/jsdelta)

Watch a website's JavaScript and get told once about each new API endpoint, even when its bundles are renamed on every deploy.

![The demo: a first look, then three new endpoints and one gone after a deploy](https://raw.githubusercontent.com/Brutus1066/jsdelta/main/docs/jsdelta.png)

New features reach the JavaScript before anyone announces them: an admin route, a new API host, a GraphQL mutation. Tools that watch a fixed `main.js` stop working on the first deploy, because modern sites ship `main.3f9a1c.js` and rename it every time. jsdelta watches the page instead. Each run it finds the scripts the page loads now, follows them to their lazy-loaded chunks, reads the endpoints out of them and tells you only about the ones it has never seen, and which ones are gone. It is one program with one local file: no server, no database to set up.

## Install

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Brutus1066/jsdelta/main/install.ps1 | iex
```

On Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/Brutus1066/jsdelta/main/install.sh | sh
```

Both check the download's SHA-256 and put `jsdelta` on your PATH. Or use `cargo install jsdelta --locked` with Rust 1.89 or newer. Every release file has a signed build attestation: `gh attestation verify FILE --repo Brutus1066/jsdelta`.

## Usage

Try it on a made-up site, without a network: `jsdelta demo`.

Look once, without watching:

```sh
jsdelta scan https://app.example.com            # every endpoint the scripts mention
jsdelta scan https://app.example.com --files    # with the script each came from
jsdelta scan https://app.example.com --plain    # only the endpoints, for other programs
jsdelta scan https://app.example.com --json
```

Watch:

```sh
jsdelta add https://app.example.com             # records what exists now; only later endpoints are news
jsdelta add --from pages.txt                    # many pages, one on each line
jsdelta run                                     # look again, show what is new, send alerts
jsdelta watch --every 6h                        # keep running, if you have no cron
jsdelta seen --since 7d                         # what was new lately
jsdelta show https://app.example.com            # everything known about a page; --gone for what left
jsdelta list
jsdelta remove https://app.example.com
```

```
https://app.example.com/  3 new endpoints, 1 gone (3 scripts)
  ! /api/admin/users/{}/impersonate  POST  in /static/js/staff.03be.js
  ! graphql mutation DeleteTeam  in /static/js/staff.03be.js
  ! https://internal-api.example.net/v2/export  POST  in /static/js/staff.03be.js
  - /api/reports/{}/pdf
```

`{}` stands for a part filled in at run time. The method is shown when the code of the call says it.

`!` marks endpoints with a word such as admin, internal, debug, upload, export, token or key in them, and they come first. Whole words count, also inside names code uses (`resetPassword`, `apiKeys`), so `/api/keyboard-layouts`, `/blog/latest` and `https://example.dev` are not marked.

Compare two builds, for example your own before you publish it:

```sh
jsdelta diff old-build new-build                # folders; exits with 3 when there are new endpoints
jsdelta scan https://app.example.com --json > before.json
jsdelta diff before.json https://app.example.com
```

### Exit codes

| Code | Meaning |
|------|---------|
| 0 | nothing new |
| 3 | new endpoints (`run`, `diff`) |
| 2 | a page or one of its scripts could not be read, an alert was not delivered, or jsdelta could not run |

`2` wins over `3`: news from a look that missed a script may not be all the news. An endpoint that is gone is shown but is not news. `scan` exits with `0`, or `2` when a script could not be read; what it could not read is always written to standard error, also when the output goes to a file. These are the codes every Kindware tool uses.

If a programme asks you to identify your traffic, give the header; it goes to the watched host only, never to a CDN or anyone else, and only over the scheme you gave:

```sh
jsdelta add https://app.example.com -H "X-Bug-Bounty: yourname"
```

## Alerts

```sh
jsdelta notify add discord -        # then paste the webhook address
jsdelta notify add slack -
jsdelta notify add telegram - 123456789
jsdelta notify add ntfy my-topic
jsdelta notify add webhook https://example.net/hook
jsdelta notify test
```

`-` reads the secret from the keyboard, so it stays out of your shell history. An endpoint stays queued until a service accepts the message holding it. Messages ask Discord, Slack and Telegram not to preview links, which would call the endpoints.

## What it finds

- Paths in string literals (`/api/v2/users`, `/teams/:slug/billing`), with template parts shown as `{}`.
- The same put together in code: `"/teams/"+id+"/billing"` is `/teams/{}/billing`.
- API paths written without the leading slash (`api/...`, `v1/...`, `graphql`).
- Full addresses, `wss://` too, except documentation, social and well-known library links. `localhost` addresses are kept: they are often leftovers from development.
- The HTTP method, from calls such as `x.post("/a")` and `fetch("/a", {method: "POST"})`.
- GraphQL operations, from `gql` text and from compiled Apollo and Relay documents.
- Scripts named by `<script src>`, `<link rel="modulepreload">` and preloads, inline scripts and JSON data islands, then chunks named in the scripts, including webpack's chunk maps and Next.js build manifests.

Scripts are split into tokens as JavaScript defines them, so a quote in a comment or a regular expression hides nothing. On 11 bundles of 0.8 to 27 MB (VS Code, TypeScript, Playwright and others) it finds exactly the strings and regular expressions the acorn parser finds. Lazy-loaded chunks are tested on apps built with webpack 5.114, Next.js 16.5 (Turbopack and webpack), Vite 6 and 8 and esbuild 0.28.

## What it does not do

- It never runs the JavaScript. Endpoints built at run time from pieces it cannot see are missed.
- It reads the page as a visitor without a login would, unless you give a header. Pages behind a login or a bot check show an error, not an empty result.
- Analytics, ads and chat widget scripts are skipped; `add` or `scan` with `--third-party` reads them too.
- At most 1000 scripts per page, or as many as `--max-scripts` says. A page with more counts as incomplete.
- It cannot tell what the server allows: an endpoint in a script may need a login, or no longer work.
- A page cannot make jsdelta call addresses on your own computer or private network, unless the page you watch is there itself. This is checked when a name is resolved, so a public name that points to `127.0.0.1` or a cloud metadata address is refused as well. Behind a proxy (`HTTPS_PROXY`), the proxy resolves names, and only addresses written into a link are checked.
- A script larger than 32 MB is not read, and the look counts as incomplete.
- It does not test or call the endpoints it finds.

Only watch sites you are allowed to test, and respect a programme's rules on automated traffic. A run asks for the page and its scripts once, as a browser would.

## The file

Everything is kept in one SQLite file in your user data folder, readable only by you on Linux. Set `JSDELTA_DB` or `--db` to use another. Webhook addresses and header values in it are secrets: on a shared computer keep it out of shared folders.

Endpoints are never forgotten, so one that disappears and comes back is not news twice. It is shown as gone, and later as back. Nothing counts as news until one complete look, with every script of the page read, has been recorded; an update of jsdelta that reads scripts better takes one such look again.

## Licence

MIT or Apache-2.0, as you like.
