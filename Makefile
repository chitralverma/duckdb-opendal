PROJ_DIR := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

# Configuration of extension
EXT_NAME=opendal
EXT_CONFIG=${PROJ_DIR}extension_config.cmake

# Submodules live at the root. Point the ci-tools makefile at the DuckDB
# source there (DUCKDB_SRCDIR is declared with ?= so this override wins).
DUCKDB_SRCDIR := ./duckdb/

# Include the Makefile from extension-ci-tools. Its first target (`all: release`)
# stays the default goal, so a bare `make` still builds the extension.
include extension-ci-tools/makefiles/duckdb_extension.Makefile

# ── Test targets (see CONTRIBUTING.md, Testing) ─────────────────────────────
.PHONY: test-local test-tiers test-cpp fixtures
UNITTEST_BIN := ./build/release/test/unittest
SERVICES_DIR := test/services
FIXTURES_DIR := $(SERVICES_DIR)/fixtures
SERVICE_DIR = $(SERVICES_DIR)/$*
TIER_ID := $(shell pwd -P | cksum | cut -d ' ' -f 1)
COMPOSE = docker compose -p opendal-$*-$(TIER_ID) -f $(SERVICE_DIR)/docker-compose.yml
TIER_ADDRESSES = $(COMPOSE) ps --format '{{$$s := .Service}}{{range .Publishers}}{{if .PublishedPort}}{{$$s}} {{.TargetPort}} {{.URL}}:{{.PublishedPort}}{{println}}{{end}}{{end}}' | \
	awk 'NF == 3 && !seen[$$1 FS $$2]++ { s = toupper($$1); gsub(/[^A-Z0-9]/, "_", s); n++; a = $$3; print "export OPENDAL_TIER_ADDRESS_" s "_" $$2 "=" a } \
	END { if (!n) { print "$* publishes no port. Is the tier up?" > "/dev/stderr"; exit 1 } if (n == 1) print "export OPENDAL_TIER_ADDRESS=" a }'
NEED_COMPOSE = test -f $(SERVICE_DIR)/docker-compose.yml || \
	{ echo "no $(SERVICE_DIR)/docker-compose.yml — '$*' is not an emulator tier" >&2; exit 2; }

fixtures: ## Generate the shared external-object test fixtures
	mkdir -p build $(FIXTURES_DIR)
	@# A running tier bind-mounts single files, so `fixtures` never replaces one.
	@test -f $(FIXTURES_DIR)/ext_seed.parquet || { ./build/release/duckdb -c "COPY (SELECT range AS id, range * 2 AS d FROM range(100)) TO 'build/ext_seed.parquet.tmp' (FORMAT parquet);" && mv build/ext_seed.parquet.tmp $(FIXTURES_DIR)/ext_seed.parquet || { rm -f build/ext_seed.parquet.tmp; exit 1; }; }
	@test -f $(FIXTURES_DIR)/ext_seed.csv || { ./build/release/duckdb -c "COPY (SELECT range AS id, 'v' || range AS v FROM range(50)) TO 'build/ext_seed.csv.tmp' (FORMAT csv, HEADER);" && mv build/ext_seed.csv.tmp $(FIXTURES_DIR)/ext_seed.csv || { rm -f build/ext_seed.csv.tmp; exit 1; }; }
	@# ~27 MB of uncompressed rows in 5 row groups, so a footer or
	@# one-column read is far smaller than the object (test/sql/cache.test).
	@test -f $(FIXTURES_DIR)/ext_big.parquet || { ./build/release/duckdb -c "COPY (SELECT range AS id, md5(range::VARCHAR) || md5((range + 1)::VARCHAR) || md5((range + 2)::VARCHAR) AS pad FROM range(250000)) TO 'build/ext_big.parquet.tmp' (FORMAT parquet, COMPRESSION uncompressed, ROW_GROUP_SIZE 50000);" && mv build/ext_big.parquet.tmp $(FIXTURES_DIR)/ext_big.parquet || { rm -f build/ext_big.parquet.tmp; exit 1; }; }

# Echoes each unittest command, so that a failed tier can be run again directly.
# `--test-dir .` replaces the test root that the build stores in the binary. The Linux CI
# build stores the path inside its build container.
test-common-%: ## Run the common suite and the service tests for a service (e.g. test-common-fs)
	@if [ -f $(SERVICE_DIR)/docker-compose.yml ]; then \
	    addresses=$$($(TIER_ADDRESSES)) || exit $$?; \
	    echo "$$addresses"; eval "$$addresses"; fi; \
	  cfg=$$(python3 $(SERVICES_DIR)/render_config.py $*) || exit $$?; \
	  [ -n "$$cfg" ] || exit 0; \
	  env_file=$(SERVICE_DIR)/client.env; \
	  if [ -f "$$env_file" ]; then echo "set -a; . ./$$env_file; set +a"; set -a; . "./$$env_file"; set +a; fi; \
	  client=; if [ -f $(SERVICE_DIR)/client.sh ]; then client="sh $(SERVICE_DIR)/client.sh "; fi; \
	  run() { echo "DUCKDB_TEST_CONFIG=$$cfg $$client$(UNITTEST_BIN) --test-dir . '$$1'"; \
	          DUCKDB_TEST_CONFIG=$$cfg $$client$(UNITTEST_BIN) --test-dir . "$$1"; }; \
	  run "test/sql/*" || exit $$?; \
	  for test in $(SERVICE_DIR)/*.test; do if [ -f "$$test" ]; then run "$$test" || exit $$?; fi; done

test-local: test-common-fs test-common-memory test-cpp ## Run the fs, memory and C++ tests (no Docker)

test-cpp: ## Run the C++ tests in test/unittest
	./build/release/test/unittest_opendal

test-tiers: ## Run every tier like CI does (needs Docker), then print results
	python3 $(SERVICES_DIR)/run_tiers.py

%-up: fixtures ## Start + provision a service tier (e.g. s3-up)
	@$(NEED_COMPOSE)
	$(COMPOSE) up -d --wait
	@if $(COMPOSE) config --profiles | grep -qx init; then $(COMPOSE) run --rm init; fi
	@$(TIER_ADDRESSES)

%-down: ## Stop and remove a service tier (e.g. s3-down)
	@$(NEED_COMPOSE)
	$(COMPOSE) down -v --rmi local
	python3 $(SERVICES_DIR)/render_config.py --remove $*

# ── Rust convenience targets (crate lives in opendal/core) ───────────────────
.PHONY: rust-build rust-test rust-fmt rust-fmt-check cpp-fmt format-all rust-lint rust-clean cargo-clean notices clean-all help
CARGO_MANIFEST := opendal/Cargo.toml
CARGO_ABOUT ?= cargo-about
NOTICES_OUT ?= build/THIRD_PARTY_NOTICES.txt
PYTHON ?= $(if $(shell command -v uv 2>/dev/null),uv run --no-dev python,python3)

rust-build: ## Build the Rust core (release)
	cargo build --release --manifest-path $(CARGO_MANIFEST)

rust-test: ## Run the Rust unit tests
	cargo test --release --manifest-path $(CARGO_MANIFEST)

rust-fmt: ## Format the Rust sources
	cargo fmt --manifest-path $(CARGO_MANIFEST)

rust-fmt-check: ## Check Rust formatting without modifying files (CI)
	cargo fmt --manifest-path $(CARGO_MANIFEST) --all -- --check

format-all: format-fix rust-fmt ## Format both C++ and Rust sources

rust-lint: ## Lint the Rust sources (clippy, warnings as errors)
	cargo clippy --release --manifest-path $(CARGO_MANIFEST) --all-targets -- -D warnings

rust-clean cargo-clean: ## Clean the Rust build artifacts (target/)
	cargo clean --manifest-path $(CARGO_MANIFEST)

notices: ## Generate third-party licence notices (build/THIRD_PARTY_NOTICES.txt)
	$(PYTHON) scripts/generate_notices.py --output "$(NOTICES_OUT)" --cargo-about "$(CARGO_ABOUT)"

# Make the extension-ci-tools `clean` also clean the Rust artifacts, so a single
# `make clean` is consistent. `clean-all` is a friendly alias.
clean: cargo-clean
clean-all: clean ## Clean everything (build/, testext/, DuckDB tree, and Rust target/)

help: ## Show this help
	@echo "opendal — make targets (bare 'make' builds the extension via 'all: release'):"
	@grep -hE '^[a-zA-Z_-]+.*:.*## .*$$' $(MAKEFILE_LIST) | \
	  awk 'BEGIN {FS = ":.*## "}; {printf "  \033[36m%-14s\033[0m %s\n", $$1, $$2}'
