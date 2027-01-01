# COPR custom source method: make_srpm. Enable networking for the Rust build.
.PHONY: srpm
srpm:
	dnf -y install --setopt=install_weak_deps=False git rpm-build python3
	git config --global --add safe.directory '*'
	bash scripts/package-rpm.sh --srpm "$(outdir)"
