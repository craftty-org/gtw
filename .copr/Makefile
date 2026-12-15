# Used by COPR's SCM source type with build method "make srpm".
# COPR's `spec` variable is the clone directory, not the spec file, so it is
# ignored here in favour of SPEC_FILE.
.RECIPEPREFIX := >

DNF       ?= dnf
SPEC_FILE := $(CURDIR)/gtw.spec
outdir    ?= $(CURDIR)

NAME         := gtw
VERSION      := 0.2.6
UPSTREAM_DIR := gtw-$(VERSION)
SRC_URL      := https://github.com/craftty-org/gtw/archive/refs/tags/v$(VERSION).tar.gz

.PHONY: srpm
srpm:
> @echo "CURDIR=$(CURDIR) SPEC_FILE=$(SPEC_FILE) outdir=$(outdir) VERSION=$(VERSION)"
> $(DNF) -y install cargo rust rpm-build curl tar xz git gcc cmake
> curl -fsSL -o $(NAME)-$(VERSION).tar.gz $(SRC_URL)
> tar -xzf $(NAME)-$(VERSION).tar.gz
> cd $(UPSTREAM_DIR) && cargo vendor vendor > vendor-config.toml
> tar -cJf $(NAME)-$(VERSION)-vendor.tar.xz -C $(UPSTREAM_DIR) vendor vendor-config.toml
> rpmbuild -bs $(SPEC_FILE) --define "_sourcedir $(CURDIR)" --define "_srcrpmdir $(outdir)"
