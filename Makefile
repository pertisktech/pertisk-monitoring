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


# Delete a tag (local and remote).
delete-tag:
ifndef TAG
	$(error TAG is not set. Usage: make delete-tag TAG=1.0.0)
endif
	@echo "Deleting tag $(TAG)..."
	git tag -d $(TAG)
	git push origin -d $(TAG)

# Create a new tag.
create-tag:
ifndef TAG
	$(error TAG is not set. Usage: make create-tag TAG=1.0.0)
endif
	@echo "Creating tag $(TAG)..."
	git tag $(TAG)
	git push origin $(TAG)

# Delete and recreate a tag (force update). Use after amending a release commit.
# Usage: make retag TAG=1.0.0
retag:
ifndef TAG
	$(error TAG is not set. Usage: make retag TAG=1.0.0)
endif
	@echo "Recreating tag $(TAG)..."
	@echo "Deleting local tag (if exists)..."
	-git tag -d $(TAG) 2>/dev/null || true
	@echo "Deleting remote tag (if exists)..."
	-git push origin -d $(TAG) 2>/dev/null || true
	@echo "Creating new tag $(TAG)..."
	git tag $(TAG)
	@echo "Pushing tag $(TAG) to origin..."
	git push origin $(TAG)
	@echo "✓ Tag $(TAG) created and pushed successfully"

clean-tag: retag
# Docker images and Helm charts.
IMAGE ?= registry.tools.thaidevops.co/pertisk-tech/pertisk-monitoring
CHART_VERSION := $(shell awk '/^version:/ {print $$2; exit}' deploy/helm/pertisk-monitoring/Chart.yaml)
GIT_VERSION := $(shell python3 scripts/version.py)
VERSION ?= $(if $(GIT_VERSION),$(GIT_VERSION),$(CHART_VERSION))
RELEASE_DIR ?= dist/release
HELM_CHART_REPO_URL ?= https://charts.tools.thaidevops.co

.PHONY: version docker docker-push docker-multi package-helm helm-package release-helm publish-helm release deploy-lab

version:
	@echo "$(VERSION)"

deploy-lab:
ifndef KUBECONFIG
	$(error KUBECONFIG is not set. Usage: make deploy-lab KUBECONFIG=/path/to/kubeconfig)
endif
	python3 scripts/deploy-lab.py --kubeconfig "$(KUBECONFIG)" --version "$(VERSION)" $(ARGS)

docker:
	VERSION="$(VERSION)" IMAGE="$(IMAGE)" PLATFORMS="$(PLATFORMS)" PUSH=0 \
		ARCHIVE_DIR="$(ARCHIVE_DIR)" bash scripts/build-image.sh

docker-push docker-multi:
	VERSION="$(VERSION)" IMAGE="$(IMAGE)" PLATFORMS="$(PLATFORMS)" PUSH=1 \
		ARCHIVE_DIR="$(ARCHIVE_DIR)" bash scripts/build-image.sh

package-helm helm-package:
	VERSION="$(VERSION)" APP_VERSION="$(VERSION)" IMAGE_REPOSITORY="$(IMAGE)" IMAGE_TAG="$(VERSION)" \
		PACKAGE_ONLY=1 RELEASE_DIR="$(RELEASE_DIR)" bash scripts/publish-helm.sh

release-helm publish-helm:
	VERSION="$(VERSION)" APP_VERSION="$(VERSION)" IMAGE_REPOSITORY="$(IMAGE)" IMAGE_TAG="$(VERSION)" \
		PACKAGE_ONLY=0 RELEASE_DIR="$(RELEASE_DIR)" HELM_CHART_REPO_URL="$(HELM_CHART_REPO_URL)" \
		bash scripts/publish-helm.sh

release: docker-push release-helm
