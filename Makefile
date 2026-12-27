.PHONY: build package check lint test

NAME = rex-file-viewer
# A target to build for, or nothing for this machine's own.
TARGET =
RELEASE = target/$(TARGET)/release
ARCHIVE = target/$(NAME)-$(or $(TARGET),$(shell rustc --print host-tuple)).tar.gz

build:
	cargo build --locked --release --target-dir target $(if $(TARGET),--target $(TARGET))

package: build
	python3 scripts/third-party.py > $(RELEASE)/THIRD_PARTY.md
	COPYFILE_DISABLE=1 tar -czf $(ARCHIVE) LICENSE README.md -C $(RELEASE) THIRD_PARTY.md $(NAME)

check: lint test

lint:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings

test:
	cargo test --locked
