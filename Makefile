CARGO ?= cargo
RUNTIME ?= $(shell command -v podman >/dev/null 2>&1 && echo podman || echo docker)
IMAGE ?= localhost/amaru-light:latest
TARGET ?=
CONFIG ?= amaru.yaml
# The unit tests make many throwaway commits and pushes. Keep them off the
# developer's own Git settings: a global hook (a secret scanner, say) can take
# seconds per commit and push the tests past their timeouts. The tests set
# the identity they commit with themselves; tests/serve.rs isolates its own.
TEST_GIT = GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

.PHONY: help web web-dev web-check screenshots attach-screenshots install package image image-check check fmt fmt-check clippy test itest test-postgres doctor serve status clean

help:
	@echo "Amaru Light"
	@echo "  make web                     build the web page into web/dist (needs Node.js)"
	@echo "  make web-dev                 run the web page with live reload against a running daemon"
	@echo "  make screenshots             screenshots of the web page into web/screenshots (podman or docker)"
	@echo "  make attach-screenshots PR=n post them on pull request n (gh)"
	@echo "  make install                 build the web page and the release binaries (amaru, amaru-guard, amaru-bot)"
	@echo "  make package                 build an installable archive in dist/"
	@echo "  make image                   build the base image (podman or docker)"
	@echo "  make image-check             build the base image and smoke-test it"
	@echo "  make check                   format check, lint and test (Rust)"
	@echo "  make itest                   amaru serve end to end against a stand-in GitHub and agent (needs gh)"
	@echo "  make test-postgres           tests of amaru-runtime that need the PostgreSQL server at AMARU_TEST_POSTGRES"
	@echo "  make web-check               type check, lint, unused code, format check, test and build the page"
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
	cd web && npm ci && npm run typecheck && npm run lint && npm run unused && npm run format:check && npm test && npm run build

## Screenshots of the checked-out commit's web page, with made-up data;
## PR=n takes a pull request's head, REF=rev another commit.
screenshots:
	RUNTIME="$(RUNTIME)" ./scripts/screenshots.sh $(if $(PR),--pr "$(PR)","$(or $(REF),HEAD)")

## Post the screenshots on a pull request after reviewing it.
attach-screenshots:
	./scripts/attach-screenshots.sh "$(PR)"

install: web
	$(CARGO) build --release --locked -p amaru-light -p amaru-guard -p amaru-bot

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

## The tests give Git the names their commits are made with; identity
## variables in the environment would win over those and change the commits.
NO_GIT_IDENTITY = env -u GIT_AUTHOR_NAME -u GIT_AUTHOR_EMAIL -u GIT_AUTHOR_DATE -u GIT_COMMITTER_NAME -u GIT_COMMITTER_EMAIL -u GIT_COMMITTER_DATE

test:
	$(NO_GIT_IDENTITY) $(TEST_GIT) $(CARGO) test --locked --workspace

## The tests of amaru-runtime that need PostgreSQL: a server at AMARU_TEST_POSTGRES,
## whose user may create databases (it makes some named amaru_test_*).
test-postgres:
	$(CARGO) test --locked -p amaru-runtime postgres -- --ignored

## `amaru serve` end to end against simhub and simhub-agent (needs gh and Git 2.38 or later).
itest:
	$(CARGO) build --locked -p simhub --bin simhub-agent
	$(NO_GIT_IDENTITY) $(CARGO) test --locked -p amaru-light --test serve -- --ignored

doctor:
	$(CARGO) run --locked --bin amaru -- -c "$(CONFIG)" doctor

serve:
	$(CARGO) run --locked --bin amaru -- -c "$(CONFIG)" serve

status:
	$(CARGO) run --locked --bin amaru -- -c "$(CONFIG)" status

clean:
	$(CARGO) clean
