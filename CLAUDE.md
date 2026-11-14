# Working in loom

Read [`README.md`](README.md) for the map and the newest plan in `.plans/` for what to build next.
The plan is the spec: build its phases in order, one commit per phase, and keep the README true when
something moves.

Every phase is test-first. Write the test, watch it fail for the expected reason, then implement.
Run only the tests for what you touched, such as `cargo test -p loomd <name>` or the one nvim spec,
never the whole set.

Tests never touch the real vault or socket. Point loomd at a temp directory and a temp socket.
