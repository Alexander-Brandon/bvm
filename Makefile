# A rebuild must name its profile. Everyday builds default to local.
ifneq ($(filter rebuild,$(MAKECMDGOALS)),)
ifneq ($(origin PROFILE),command line)
$(error Use make rebuild PROFILE=local or make rebuild PROFILE=optimized)
endif
endif
PROFILE ?= local
ifeq ($(PROFILE),local)
cargo_profile := local
else ifeq ($(PROFILE),optimized)
cargo_profile := release
else
$(error PROFILE must be local or optimized)
endif

.PHONY: install rebuild run check test clean help

# Cargo checks the checkout for changes and reuses cached dependencies.
install rebuild:
	cargo install --path . --locked --profile $(cargo_profile)

run:
	cargo run --locked --profile $(cargo_profile) -- $(ARGS)

check:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings

test:
	cargo test --workspace --locked

clean:
	cargo clean

help:
	@printf '%s\n' \
	  'make / make install  Build and install locally (default PROFILE=local)' \
	  'make rebuild PROFILE=local      Rebuild and install incrementally' \
	  'make rebuild PROFILE=optimized  Rebuild and install with full LTO' \
	  'PROFILE=local or PROFILE=optimized also works with make, install and run' \
	  'make run      Run the checkout without installing (ARGS="path/to/file")' \
	  'make check    Check formatting and run Clippy' \
	  'make test     Run all workspace tests' \
	  'make clean    Remove cached build artifacts'
