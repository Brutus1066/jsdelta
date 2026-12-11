# Changelog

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
