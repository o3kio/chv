# CHV Makefile
# Quick commands for building, testing, linting, packaging, and local installation.
#
# Common workflow:
#   make check          # Run all checks (fmt, lint, test, build, version)
#   make build          # Debug build
#   make build-release  # Release build + UI
#   make package-local  # Build .deb and .rpm packages
#   make package-smoke  # Verify packages
#   make clean          # Clean build artifacts

.PHONY: all build build-debug build-ui build-release release dev-install clean test fmt lint check
.PHONY: package-deb package-rpm package-local package-smoke package-check bump-version
.PHONY: integration-kvm integration-kvm-source integration-kvm-packages check-no-println
.PHONY: check-rc-drift release-branch-check netbox-demo netbox-qualify netbox-qualify-env docs-check adr-check

BUMP_TYPE ?= patch

all: build build-ui

build:
	cargo build --workspace

build-debug: build

build-ui:
	cd ui && npm install && npm run build

build-release: build-ui
	cargo build --workspace --release

release: build-release
	./scripts/build-release.sh

dev-install:
	sudo ./scripts/dev-install.sh

# Interactive NetBox projection demo (issue #586, ADR-024): boots the
# chv-netbox-sim simulator plus a demo-mode controlplane (plain-HTTP
# NetBox client, double-gated) and the built UI on localhost, with a
# seeded starter topology ready to Dry run / Export. See
# docs/dev/netbox-demo.md for the click-path and fault simulation.
netbox-demo:
	./scripts/netbox-demo.sh

# Real-NetBox qualification lane (issue #586, ADR-024 decision 4):
# boots the pinned disposable NetBox compose stack
# (deploy/netbox-qualification) and runs the composed projection
# scenarios against the real instance — the drift tripwire for the
# in-process simulator. Add --record to also refresh the golden
# netbox4 fixtures from the live instance. Docker required.
netbox-qualify:
	./scripts/netbox-qualify.sh

# Boot (or reuse) the qualification stack and print the
# NETBOX_QUALIFICATION_URL / NETBOX_QUALIFICATION_TOKEN pair for
# driving the lane from a shell (stack stays up; implies --keep):
#   eval "$(make netbox-qualify-env)"
netbox-qualify-env:
	./scripts/netbox-qualify.sh --print-env

# CI parity: nextest runs unit/integration tests, then doctests run
# separately because nextest does not support them. Install with
# `cargo install cargo-nextest --locked` if needed.
test:
	cargo nextest run --workspace --no-fail-fast
	cargo test --workspace --doc

fmt:
	cargo fmt --all

lint:
	cargo clippy --workspace -- -D warnings

check-no-println:
	./scripts/check-no-println.sh

# ADR identifier and redirect guard. The same invocation runs in CI's
# Documentation links job; see scripts/check-adr-identifiers.py.
adr-check:
	python3 -B scripts/check-adr-identifiers.py

# Documentation link/anchor, ADR identifier, and issue closure ledger guards.
# The same invocations run in CI's Documentation links job.
docs-check:
	python3 -B -m unittest tests/test_check_release_status.py
	python3 -B scripts/check-release-status.py --check
	python3 -B -m unittest tests/test_check_issue_closure_ledger.py
	python3 -B scripts/check-issue-closure-ledger.py
	python3 -B scripts/check-adr-identifiers.py
	python3 -B scripts/check-docs-links.py
	python3 -B scripts/check-docs-links.py docs/labs
	python3 -B scripts/check-docs-links.py docs/DEPLOYMENT-ARCHITECTURE.md docs/release docs/evidence/production-readiness/v0.4.0-rc23
	python3 -B scripts/check-docs-links.py docs/specs/adr docs/decisions
	python3 -B scripts/check-docs-links.py docs/governance/ISSUE_CLOSURE_LEDGER.md

# Frozen release-branch gate: RCs and stable tags are cut from
# release/<major>.<minor> (v0.4.0 -> release/0.4), never from main. Verify the
# current revision belongs to that branch.
release-branch-check:
	./scripts/release/check-release-branch.sh check --version "v$(shell cat VERSION)"

# Stable gate: only docs/ and CHANGELOG.md may differ from the highest rc.N
# tag, and both the candidate and its RC base must be contained in the frozen
# release branch. Exits non-zero while the release branch carries unqualified
# product changes — that is the signal to cut a new RC rather than tag stable.
# This mirrors release.yml (`--require-base` and release-branch targeting, so a
# missing rc tag or a branch mismatch fails instead of silently skipping).
check-rc-drift:
	./scripts/check-rc-drift.sh --base-prefix v$(shell cat VERSION) --require-release-branch --require-base --strict

check:
	./scripts/check-release-local.sh

package-local: build-release
	./scripts/build-packages.sh

package-deb: build-release
	./scripts/build-packages.sh --format deb

package-rpm: build-release
	./scripts/build-packages.sh --format rpm

package-smoke:
	./scripts/smoke-packages.sh

package-check:
	./scripts/package/check-package-files.sh

package-safety:
	./scripts/package/check-safety.sh

package-smoke-deb:
	./scripts/package/smoke-deb.sh dist/packages

package-smoke-rpm:
	./scripts/package/smoke-rpm.sh dist/packages

# #549: the converged WebUI serving shape's container package-smoke leg
# (proxy-only nginx edge + [webui] enabled, from the built .debs).
package-smoke-webui:
	./scripts/package/smoke-webui.sh dist/packages

integration-kvm: build-release package-deb
	sudo ./scripts/integration/kvm-smoke.sh --packages dist/packages

integration-kvm-source: build-release
	sudo ./scripts/integration/kvm-smoke.sh --source

integration-kvm-packages:
	sudo ./scripts/integration/kvm-smoke.sh --packages dist/packages

nightly: build-release package-deb package-rpm
	CHV_PKG_PRERELEASE="nightly.$$(date +%Y%m%d).g$$(git rev-parse --short HEAD)" \
		./scripts/build-packages.sh --skip-build

publish-repo-dry-run:
	@NIGHTLY_SUFFIX="nightly.$$(date +%Y%m%d).g$$(git rev-parse --short HEAD)"; \
	PKG_VERSION="$$(CHV_PKG_PRERELEASE="$$NIGHTLY_SUFFIX" ./scripts/version.sh --deb)"; \
	./scripts/publish/publish-repo.sh \
		--packages dist/packages \
		--channel nightly \
		--version "$$PKG_VERSION" \
		--dry-run

changelog:
	@VERSION="$$(cat VERSION)"; \
	./scripts/release/extract-changelog.sh "$$VERSION" || true

release-dry-run:
	@echo "Running release dry-run build..."
	@make build-release
	@make package-local
	@make package-check
	@make package-safety
	@make package-smoke-deb
	@make package-smoke-rpm
	@echo "Dry-run complete. Artifacts are in dist/"

sign-checksums:
	./scripts/release/sign-checksums.sh dist/packages/SHA256SUMS

verify-checksums:
	@cd dist/packages && sha256sum -c SHA256SUMS

package-lifecycle-deb:
	@if [ ! -d dist/packages-old ]; then \
		echo "Building old version packages for lifecycle test..."; \
		PACKAGE_VERSION=0.0.1 ./scripts/build-packages.sh --skip-build --format deb; \
		mkdir -p dist/packages-old; \
		cp dist/packages/*.deb dist/packages-old/; \
		echo "Building new version packages..."; \
		./scripts/build-packages.sh --skip-build --format deb; \
	fi
	./scripts/package/lifecycle-deb.sh --new-packages dist/packages --old-packages dist/packages-old

package-lifecycle-rpm:
	@if [ ! -d dist/packages-old ]; then \
		echo "Building old version packages for lifecycle test..."; \
		PACKAGE_VERSION=0.0.1 ./scripts/build-packages.sh --skip-build --format rpm; \
		mkdir -p dist/packages-old; \
		cp dist/packages/*.rpm dist/packages-old/; \
		echo "Building new version packages..."; \
		./scripts/build-packages.sh --skip-build --format rpm; \
	fi
	./scripts/package/lifecycle-rpm.sh --new-packages dist/packages --old-packages dist/packages-old

package-lifecycle: package-lifecycle-deb package-lifecycle-rpm

bump-version:
	./scripts/bump-version.sh $(BUMP_TYPE)

clean:
	cargo clean
	rm -rf dist/
