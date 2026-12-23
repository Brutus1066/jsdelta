# Changelog

## 1.0.0 - 2026-12-23

Your file from 0.1 or 0.2 is taken over. The first complete look at each page after the update
only learns what this version reads better: it shows it once, sends no alert and exits `0`.
An older jsdelta cannot open the file afterwards.

Reading scripts:

- Scripts are now split into tokens the way JavaScript does it. Before, one quote in a comment
  or a regular expression could hide everything up to the next one. In 11 large bundles, 0.2.0
  missed up to 60% of the strings; now all of them are found, compared with the acorn parser.
- `"/users/"+id+"/posts"` and `"/users/".concat(id,"/posts")` are one endpoint,
  `/users/{}/posts`, as `/users/${id}/posts` always was. `${base}/users` is found as `/users`.
- The HTTP method is shown when the call says it: `/api/users/{}  DELETE`.
- `ws://` and `wss://` addresses, GraphQL operations Relay left on the server, and constants in
  `JSON.parse('...')`.
- Webpack chunks are found however webpack 4 and 5 write their names, up to 5.114: with a name or
  a number, any separator, the hash in the query. They come from webpack's public path when that
  is on another host.
- Paths Next.js uses for itself, such as `/_next/data/`, are left out.
- Chunks named in inline scripts are followed, also in what Next.js streams to the page.
- Scripts in HTML comments and in `data-src` are no longer asked for.

Watching:

- A chunk that could not be read (a timeout, HTTP 500) makes the look incomplete. Before, it was
  left out silently and its endpoints were news once it loaded again.
- Endpoints that disappear are shown as gone, and as back when they return. That is not news:
  no alert, exit code `0`.
- A page without any JavaScript, such as a login page or a bot check, is `NOT CHECKED` instead
  of a first look with nothing in it.
- More scripts than the limit is an incomplete look. The limit is 1000 and can be set for each
  page with `--max-scripts`; it was 400.
- `--third-party` is a setting of the page, given to `add`. `run` and `watch` no longer take it:
  a run without it after one with it would have mixed two different looks.

New commands and options:

- `diff BEFORE AFTER` compares two builds: folders, scripts, pages or files of `scan --json`.
- `scan` reads a folder or script on this computer too; `--plain` prints only the endpoints.
- `show PAGE` lists everything known about a page, `--gone` what is no longer there.
- `run PAGE...`, `add --from FILE`, `demo`, and an overview when no command is given.
- JSON and webhooks have `methods`; `run --json` has `gone`, `back` and `learned`.
- Programs for macOS, on Apple silicon and Intel.

## 0.2.0 - 2026-12-21

- Exit codes follow the Kindware contract: `0` nothing new, `3` new endpoints, `2` a page or
  script could not be read or an alert was not delivered. 0.1 exited `0` in all these cases.
- The private-network guard now works where names are resolved: a public page that names a
  host pointing to `127.0.0.1`, a private network or a cloud metadata address can no longer
  make jsdelta call it. Addresses written into links are judged by the same complete list of
  non-public ranges (carrier-grade NAT, IPv4 inside IPv6 and others were missing).
- A script larger than 32 MB is reported as not read, instead of being read in part.
- `!` marks whole words, so `keyboard`, `latest`, `devices`, `important` and a `.dev`
  domain no longer count as "key", "test", "dev", "import" and "dev".
- `scan` writes scripts it could not read to standard error even when the output is not a
  terminal, and exits `2` then.
- A page with more than 400 scripts is read up to 400 and says so.
- Character references in HTML attributes are decoded once and completely.
- A damaged list of custom headers in the data file is an error; before, requests were sent
  without the headers.
- Alerts are built by the code all Kindware tools share (`kindware-core`); messages and
  webhook bodies are unchanged.

## 0.1.1 - 2026-12-11

- README: RepoShine badge. No change to the program.

## 0.1.0 - 2026-12-10

First release.

- `scan`: every endpoint a page's scripts mention, once.
- `add`, `run`, `watch`, `seen`: watch pages and hear about each new endpoint once.
- Follows the page to its current bundles and their lazy-loaded chunks
  (webpack, Next.js, Vite), so renamed files on every deploy do not matter.
- Paths, API addresses and GraphQL operations; `!` marks ones worth a look.
- Alerts to Discord, Slack, Telegram, ntfy or any webhook.
- Custom headers, sent to the watched host only.
