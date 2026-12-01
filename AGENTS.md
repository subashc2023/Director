# Director

Facts for agents working on this repository; the standing rules are in your global instructions.

- **What it is:** a self-hosted server and web app that pools a team's AI token sources and runs a
  tree of agents on the user's machines.
- **Map:** docs/ARCHITECTURE.md, which links to a page per area in docs/architecture/.
  `crates/directord`: the server (`chat.rs` + `chat/` the agent loop, `tools.rs` the tools,
  `machines.rs` + `machines/` the machines, `db.rs` the schema).
  `crates/director-machine`: the program each machine runs (`config`, `account`, `share`,
  `setup`, `status`, `link`, `service` the commands; `protocol.rs` the ops; `kernels`,
  `terminal`, `shell` the processes). `apps/web`: the web app. `docs/manual`: the agents' manual,
  compiled into the server. `plans/`: one plan per significant change, with its Progress.
- **Setup:** `pnpm install`.
- **Fast checks:** `cargo test -p directord <test name>`, `cargo test -p director-machine <test
  name>`, `pnpm --filter @director/web check` (lint, typecheck and tests).
- **Full checks** (before reporting done): `pnpm check` (the plans index, format, clippy with
  warnings as errors, every test, the web checks and its build).
- **Landing:** work goes on a branch and reaches `main` through a pull request. CI
  (`.github/workflows/`) runs `pnpm check` on Linux, and the machine program's checks on macOS
  and Windows when it changes. Merge it; don't squash, so each step's commit stays.
- **Run locally:** `cargo run -p directord` on 127.0.0.1:7777 (`DIRECTOR_ADDR`, `DIRECTOR_DATA_DIR`).
  Try a change on another port with its own data folder, never the real one.
- **Tests:** in the file they test (`mod tests`); the web app's are in `apps/web/test` (Vitest).
  Every behavior change in `crates/` gets one, and every wait in a test has a time limit.
- **Change size:** one goal per commit, aiming at about 200 lines of diff, moves not counted. Anything bigger, or that changes
  a schema, public interface, dependency or security boundary, starts as a plan in `plans/`.
- **Don't touch:** the schema's baseline (`crates/directord/src/db/baseline.sql`) and the
  migrations already in `db.rs` (add new ones); `apps/web/app/bindings` and
  `crates/directord/schema.sql` by hand (`cargo test` writes them); and `data/`.

## Local rules

- UI text is a few words. Never reuse a tool's description as UI copy.
