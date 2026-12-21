local_compose = docker-compose.local.yml
compose = docker-compose.yml

.PHONY: docker-build docker-local-serve build build-release test
docker-build:
	docker compose -f $(local_compose) build

docker-local-serve:
	docker compose -f $(local_compose) up --build

build:
	cargo build

build-release:
	cargo build --release

test:
	cargo test

release:
	python3 scripts/release.py
