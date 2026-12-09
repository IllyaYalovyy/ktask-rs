.PHONY: run check audit golden install self-host

# What the PTY tests recorded in the last run, compared with tests/golden.
SCREENS := $(CURDIR)/target/screens
# The suite gets no artifact directory: only the screen gate writes evidence.
SUITE_ENV := env -u KTASK_ARTIFACT_DIR KTASK_SCREENS_DIR="$(SCREENS)"
SUITE := $(SUITE_ENV) NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1 cargo nextest run --locked --all-targets \
	--profile default --ignore-default-filter --test-threads num-cpus --retries 0 --no-fail-fast \
	--run-ignored default --success-output final \
	--message-format libtest-json-plus --message-format-version 0.1

run:
	cargo run --locked

check:
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo deny --offline check bans licenses sources
	rm -rf "$(SCREENS)"
	bash scripts/check-tests.sh verify "$(SCREENS)" $(SUITE)
	cargo build --locked

# Known vulnerabilities and unmaintained crates in the dependency tree. It needs the network
# and its answer changes as advisories are published, so it is not part of `check`.
audit:
	cargo deny check advisories

# Records every screen again and adopts the result as tests/golden; an ignored test keeps its
# golden file. The test that reads the approved set is left to `check`, so it cannot stop the
# set from being regenerated.
golden:
	rm -rf "$(SCREENS)"
	bash scripts/check-tests.sh update "$(SCREENS)" \
		$(SUITE) -E 'not test(=every_screen_recorded_before_the_golden_set_is_in_it)'

install:
	scripts/install-user.sh

self-host:
	scripts/self-host.sh
