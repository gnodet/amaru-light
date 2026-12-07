CARGO ?= cargo
RUNTIME ?= $(shell command -v podman >/dev/null 2>&1 && echo podman || echo docker)
IMAGE ?= localhost/amaru-light:latest
TARGET ?=
CONFIG ?= amaru.yaml

.PHONY: help web web-dev web-check install package image image-check check fmt fmt-check clippy test doctor serve status clean

help:
	@echo "Amaru Light"
	@echo "  make web                     build the web page into web/dist (needs Node.js)"
	@echo "  make web-dev                 run the web page with live reload against a running daemon"
	@echo "  make install                 build the web page and the release binaries (amaru, amaru-guard)"
	@echo "  make package                 build an installable archive in dist/"
	@echo "  make image                   build the base image (podman or docker)"
	@echo "  make image-check             build the base image and smoke-test it"
	@echo "  make check                   format check, lint and test (Rust)"
	@echo "  make web-check               type check, lint, format check, test and build the page"
	@echo "  make doctor CONFIG=...       check the tools and credentials"
	@echo "  make serve CONFIG=...        run the daemon"
	@echo "  make status CONFIG=...       list recent tickets"

## Build the web page into web/dist; the daemon embeds it at build time.
web:
	cd web && npm ci && npm run build

## Run the page with live reload; it talks to a daemon on 127.0.0.1:8765.
web-dev:
	cd web && npm ci && npm run dev

## Run every web quality gate that CI runs.
web-check:
	cd web && npm ci && npm run typecheck && npm run lint && npm run format:check && npm test && npm run build

install: web
	$(CARGO) build --release --locked -p amaru-light -p amaru-guard

package: web
	CARGO="$(CARGO)" TARGET="$(TARGET)" ./scripts/package.sh

## Build the base image.
image:
	$(RUNTIME) build -f Containerfile -t "$(IMAGE)" .

## Build the base image and run the smoke test in it.
image-check: image
	RUNTIME="$(RUNTIME)" ./scripts/test-image.sh "$(IMAGE)"

## Run every Rust quality gate that CI runs.
check: fmt-check clippy test

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --locked --workspace --all-targets -- -D warnings

test:
	$(CARGO) test --locked --workspace

doctor:
	$(CARGO) run --locked --bin amaru -- -c "$(CONFIG)" doctor

serve:
	$(CARGO) run --locked --bin amaru -- -c "$(CONFIG)" serve

status:
	$(CARGO) run --locked --bin amaru -- -c "$(CONFIG)" status

clean:
	$(CARGO) clean
