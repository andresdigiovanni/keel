# Targets of development-standard. "devstd update" replaces this file.

.PHONY: devstd-setup devstd-commit devstd-release devstd-publish

devstd-setup:
	@.standard/bin/devstd setup

devstd-commit:
	@.standard/bin/devstd commit

# make release              next version, calculated from the commits
# make release PRE=rc       prerelease: alpha, beta or rc
# make release TO=1.0.0     explicit version
devstd-release:
	@.standard/bin/devstd release $(if $(PRE),--pre "$(PRE)") $(if $(TO),--as "$(TO)")

devstd-publish:
	@.standard/bin/devstd publish
