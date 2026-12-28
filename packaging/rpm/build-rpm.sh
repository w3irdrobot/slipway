#!/usr/bin/env bash
set -euo pipefail

if [[ "${DEBUG:-0}" == "1" ]]; then
	set -x
fi

WORK_DIR=""

cleanup() {
	if [[ -n "$WORK_DIR" ]]; then
		rm -rf "$WORK_DIR"
	fi
}

trap cleanup EXIT

usage() {
	cat >&2 <<'EOF'
Usage: build-rpm.sh --version <rpm-version> [options]

Build (and optionally GPG-sign) the Fedora 45 x86_64 RPM for Slipway.

Options:
  --src <dir>                   Source repository directory (default: /src)
  --out <dir>                   Output directory for RPM and metadata (default: /out)
  --version <ver>               RPM Version string (required, e.g. 0.1.0)
  --source-tarball <path>       Pre-built slipway-<ver>.tar.gz tarball (optional)
  --source-date-epoch <epoch>   Unix timestamp for RPM buildtime/mtime clamping
  --gpg-key-file <path>         Path to GPG private key (ASCII-armored or base64)
  --gpg-passphrase-file <path>  Path to GPG key passphrase file (optional)
  --expected-fingerprint <fpr>  Expected 40-char GPG primary key fingerprint (optional)
  --owner <uid:gid>             Chown output directory contents to uid:gid (optional)
  --install-deps                Install Fedora build/signing packages via dnf first
  -h, --help                    Show this help
EOF
}

install_fedora_deps() {
	local sign_enabled="$1"
	local -a packages=(
		cargo
		desktop-file-utils
		fontconfig-devel
		freetype-devel
		gcc
		libxcb-devel
		libxkbcommon-devel
		libxkbcommon-x11-devel
		pkgconf-pkg-config
		rpm-build
		rust
		tar
		vulkan-loader-devel
		wayland-devel
	)

	if [[ "$sign_enabled" == "1" ]]; then
		packages+=(gnupg2 rpm-sign)
	fi

	dnf install -y --setopt=install_weak_deps=False "${packages[@]}" >&2
}

import_gpg_key() {
	local key_file="$1"
	local passphrase_file="$2"
	local -a import_args=(--batch --import)

	if [[ -n "$passphrase_file" ]]; then
		import_args=(--batch --pinentry-mode loopback --passphrase-file "$passphrase_file" --import)
	fi

	if grep -q -- "-----BEGIN PGP PRIVATE KEY BLOCK-----" "$key_file"; then
		gpg "${import_args[@]}" "$key_file" >&2
	else
		base64 -d "$key_file" | gpg "${import_args[@]}" >&2
	fi
}

extract_primary_fingerprint() {
	local fpr_list
	fpr_list="$(gpg --list-secret-keys --with-colons | awk -F: '
		$1 == "sec" { in_sec = 1; next }
		$1 == "fpr" && in_sec { print $10; in_sec = 0 }
	')"

	local count
	count="$(printf '%s\n' "$fpr_list" | sed '/^$/d' | wc -l)"
	if [[ "$count" -ne 1 ]]; then
		printf 'Expected exactly 1 GPG secret key after import, found %s\n' "$count" >&2
		exit 1
	fi

	printf '%s\n' "$fpr_list" | tr 'a-f' 'A-F'
}

sign_and_verify_rpm() {
	local rpm_path="$1"
	local out_dir="$2"
	local key_file="$3"
	local passphrase_file="$4"
	local expected_fpr="$5"
	local work_dir="$6"

	local gnupg_home="${work_dir}/gnupg"
	mkdir -p "$gnupg_home"
	chmod 700 "$gnupg_home"
	printf 'allow-loopback-pinentry\n' >"${gnupg_home}/gpg-agent.conf"
	export GNUPGHOME="$gnupg_home"

	import_gpg_key "$key_file" "$passphrase_file"

	local actual_fpr
	actual_fpr="$(extract_primary_fingerprint)"

	if [[ -n "$expected_fpr" ]]; then
		local normalized_expected
		normalized_expected="$(printf '%s' "$expected_fpr" | tr -d '[:space:]' | tr 'a-f' 'A-F')"
		if [[ "$actual_fpr" != "$normalized_expected" ]]; then
			printf 'GPG fingerprint mismatch: got %s, expected %s\n' "$actual_fpr" "$normalized_expected" >&2
			exit 1
		fi
	fi

	local extra_args="--batch --yes"
	if [[ -n "$passphrase_file" ]]; then
		extra_args="--batch --yes --pinentry-mode loopback --passphrase-file ${passphrase_file}"
	fi

	rpmsign --addsign \
		--define "_gpg_name ${actual_fpr}" \
		--define "_gpg_sign_cmd_extra_args ${extra_args}" \
		"$rpm_path" >&2

	local pubkey_path="${out_dir}/RPM-GPG-KEY-slipway"
	gpg --batch --yes --armor --export "$actual_fpr" >"$pubkey_path"

	local verify_db="${work_dir}/rpmdb"
	mkdir -p "$verify_db"
	rpm --dbpath "$verify_db" --import "$pubkey_path" >&2

	local checksig_output
	checksig_output="$(rpm --dbpath "$verify_db" --checksig --verbose "$rpm_path")"
	printf '%s\n' "$checksig_output" >&2

	if ! grep -qiE "OpenPGP .*signature.*${actual_fpr}.*: OK" <<<"$checksig_output"; then
		printf 'RPM signature verification did not report an OK OpenPGP signature for %s\n' "$actual_fpr" >&2
		exit 1
	fi
	if grep -qiE "NOKEY|NOT OK|BAD" <<<"$checksig_output"; then
		printf 'RPM signature verification reported an untrusted or bad signature\n' >&2
		exit 1
	fi
}

main() {
	local src_dir="/src"
	local out_dir="/out"
	local rpm_version=""
	local source_tarball=""
	local source_date_epoch="${SOURCE_DATE_EPOCH:-}"
	local gpg_key_file=""
	local gpg_passphrase_file=""
	local expected_fingerprint=""
	local out_owner=""
	local install_deps="0"

	while [[ $# -gt 0 ]]; do
		case "$1" in
		--src)
			src_dir="$2"
			shift 2
			;;
		--out)
			out_dir="$2"
			shift 2
			;;
		--version)
			rpm_version="$2"
			shift 2
			;;
		--source-tarball)
			source_tarball="$2"
			shift 2
			;;
		--source-date-epoch)
			source_date_epoch="$2"
			shift 2
			;;
		--gpg-key-file)
			gpg_key_file="$2"
			shift 2
			;;
		--gpg-passphrase-file)
			gpg_passphrase_file="$2"
			shift 2
			;;
		--expected-fingerprint)
			expected_fingerprint="$2"
			shift 2
			;;
		--owner)
			out_owner="$2"
			shift 2
			;;
		--install-deps)
			install_deps="1"
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		*)
			printf 'Unknown argument: %s\n' "$1" >&2
			usage
			exit 2
			;;
		esac
	done

	if [[ -z "$rpm_version" ]]; then
		printf 'Missing required --version argument\n' >&2
		usage
		exit 2
	fi
	if [[ ! "$rpm_version" =~ ^[0-9]+(\.[0-9]+)+([~^][0-9A-Za-z.]+)?$ ]]; then
		printf 'Invalid RPM version: %s\n' "$rpm_version" >&2
		exit 2
	fi
	if [[ -n "$source_tarball" && ! -r "$source_tarball" ]]; then
		printf 'Source tarball is not readable: %s\n' "$source_tarball" >&2
		exit 1
	fi
	if [[ -n "$out_owner" && ! "$out_owner" =~ ^[0-9]+:[0-9]+$ ]]; then
		printf 'Invalid --owner value (expected uid:gid): %s\n' "$out_owner" >&2
		exit 2
	fi

	local sign_enabled="0"
	if [[ -n "$gpg_key_file" ]]; then
		if [[ ! -r "$gpg_key_file" ]]; then
			printf 'GPG key file is not readable: %s\n' "$gpg_key_file" >&2
			exit 1
		fi
		sign_enabled="1"
	fi
	if [[ -n "$gpg_passphrase_file" && ! -r "$gpg_passphrase_file" ]]; then
		printf 'GPG passphrase file is not readable: %s\n' "$gpg_passphrase_file" >&2
		exit 1
	fi

	if [[ "$install_deps" == "1" ]]; then
		install_fedora_deps "$sign_enabled"
	fi

	WORK_DIR="$(mktemp -d)"

	if [[ -z "$source_date_epoch" ]]; then
		source_date_epoch="$(date +%s)"
	fi
	export SOURCE_DATE_EPOCH="$source_date_epoch"

	local topdir="${WORK_DIR}/rpmbuild"
	mkdir -p "${topdir}"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS} "$out_dir"

	local target_tarball="${topdir}/SOURCES/slipway-${rpm_version}.tar.gz"
	if [[ -n "$source_tarball" ]]; then
		cp "$source_tarball" "$target_tarball"
	else
		tar -C "$src_dir" \
			--sort=name \
			--mtime="@${source_date_epoch}" \
			--owner=0 \
			--group=0 \
			--numeric-owner \
			--transform="s|^\.|slipway-${rpm_version}|" \
			--exclude=./.git \
			--exclude=./.worktrees \
			--exclude=./dist \
			--exclude=./result \
			--exclude=./target \
			-czf "$target_tarball" \
			.
	fi

	cp "${src_dir}/packaging/rpm/slipway.spec" "${topdir}/SPECS/slipway.spec"

	rpmbuild -bb \
		--define "_topdir ${topdir}" \
		--define "slipway_version ${rpm_version}" \
		"${topdir}/SPECS/slipway.spec" >&2

	local -a built_rpms=()
	shopt -s nullglob
	built_rpms=("${topdir}/RPMS/x86_64"/slipway-*.rpm)
	shopt -u nullglob

	if [[ "${#built_rpms[@]}" -ne 1 ]]; then
		printf 'Expected exactly 1 built RPM, found %s\n' "${#built_rpms[@]}" >&2
		exit 1
	fi

	local rpm_name
	rpm_name="$(basename "${built_rpms[0]}")"
	local out_rpm="${out_dir}/${rpm_name}"
	cp "${built_rpms[0]}" "$out_rpm"

	if [[ "$sign_enabled" == "1" ]]; then
		sign_and_verify_rpm "$out_rpm" "$out_dir" "$gpg_key_file" "$gpg_passphrase_file" "$expected_fingerprint" "$WORK_DIR"
	fi

	local -a sum_targets=("$rpm_name")
	if [[ -f "${out_dir}/RPM-GPG-KEY-slipway" ]]; then
		sum_targets+=(RPM-GPG-KEY-slipway)
	fi
	(
		cd "$out_dir"
		sha256sum "${sum_targets[@]}" >SHA256SUMS
	)

	if [[ -n "$out_owner" ]]; then
		chown -R "$out_owner" "$out_dir"
	fi

	printf '%s\n' "$rpm_name"
}

main "$@"
