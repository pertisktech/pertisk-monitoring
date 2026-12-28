.PHONY: build test lint web dev db db-stop

build:
	cargo build --workspace

test:
	cargo test --workspace

lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings

web:
	cd web && npm run build

db:
	docker compose -f deploy/local/compose.yaml up -d

db-stop:
	docker compose -f deploy/local/compose.yaml down

dev:
	bash scripts/dev.sh
