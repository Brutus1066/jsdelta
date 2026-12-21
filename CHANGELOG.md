# Changelog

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
