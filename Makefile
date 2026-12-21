# keel — development tasks. Run `make` or `make help` to list them.

CARGO ?= cargo
TARGET ?= $(shell rustc -vV | sed -n 's/^host: //p')

.DEFAULT_GOAL := help
.PHONY: help build build-release install run test test-e2e fmt lint shellcheck check package ci clean

##@ Help

help: ## Show this help
	@awk 'BEGIN { FS = ":.*## "; printf "Usage: make \033[36m<target>\033[0m\n" } \
		/^##@/ { printf "\n\033[1m%s\033[0m\n", substr($$0, 5) } \
		/^[a-zA-Z0-9_-]+:.*## / { printf "  \033[36m%-15s\033[0m %s\n", $$1, $$2 }' $(MAKEFILE_LIST)

##@ Build

build: ## Debug build
	$(CARGO) build

build-release: ## Release build of the keel binary, locked to Cargo.lock (what CI publishes)
	$(CARGO) build --release --locked --bin keel

install: ## Install keel from this checkout into ~/.local/bin
	$(CARGO) install --locked --path crates/keel --bin keel --root $(HOME)/.local

run: ## Run the debug binary; pass arguments with ARGS="workflows"
	$(CARGO) run --bin keel -- $(ARGS)

##@ Test

test: ## The test suite (stub pi binaries, no credentials)
	$(CARGO) test --locked

test-e2e: ## The acceptance tests against the real pi (needs credentials, spends a few cents)
	KEEL_E2E=1 $(CARGO) test --locked --test acceptance_pi -- --ignored

##@ Lint

fmt: ## Format the code
	$(CARGO) fmt --all

lint: ## rustfmt check and clippy over every target, warnings are errors
	$(CARGO) fmt --all --check
	$(CARGO) clippy --all-targets --locked -- -D warnings

shellcheck: ## shellcheck install.sh and scripts/
	shellcheck install.sh scripts/*.sh

check: lint test ## Everything that must pass before merging: lint + test

##@ Release

package: ## Package a release build for TARGET (default: this host) into dist/
	$(CARGO) build --release --locked --target $(TARGET) --bin keel
	bash scripts/package.sh $(TARGET)

ci: lint test build-release ## What CI checks: lint, test and the locked release build

clean: ## Remove build artifacts and dist/
	$(CARGO) clean
	rm -rf dist
