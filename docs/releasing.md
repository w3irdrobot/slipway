# Releasing Slipway

Publishing a GitHub Release runs [`.github/workflows/release.yml`](../.github/workflows/release.yml), which:

1. Verifies the release tag (`vX.Y.Z` or `vX.Y.Z-prerelease`) matches `[workspace.package].version` in [`Cargo.toml`](../Cargo.toml).
2. Populates the release body with GitHub's generated changelog (using [`.github/release.yml`](../.github/release.yml)) if the release notes were left blank.
3. Fetches the RPM signing key from Bitwarden Secrets Manager inside the gated `release` GitHub Environment.
4. Builds and GPG-signs the Fedora 45 `x86_64` RPM inside a digest-pinned Fedora 45 container via [`packaging/rpm/build-rpm.sh`](../packaging/rpm/build-rpm.sh) and [`packaging/rpm/slipway.spec`](../packaging/rpm/slipway.spec).
5. Generates a Sigstore SLSA build provenance attestation (`actions/attest`) for the signed RPM and saves the `.sigstore.json` bundle.
6. Uploads the signed `.rpm`, `.sigstore.json` bundle, `RPM-GPG-KEY-slipway`, and `SHA256SUMS` to the GitHub Release.

All GitHub Actions in `.github/workflows/` are pinned to full commit SHAs and kept current by [`.github/dependabot.yml`](../.github/dependabot.yml).

## One-time setup

GitHub stores only one secret—a read-only Bitwarden Secrets Manager access token—scoped strictly to the `release` environment. The GPG private key and passphrase live in Bitwarden.

### 1. Create a dedicated RPM signing key

On a trusted machine, generate a dedicated OpenPGP signing key for Slipway releases:

```sh
gpg --quick-generate-key "Slipway Release <your-email@example.com>" ed25519 sign 2y
gpg --list-secret-keys --keyid-format long
```

Note the 40-character primary key fingerprint, then export the ASCII-armored private key (protect it with a passphrase when prompted during generation):

```sh
gpg --armor --export-secret-keys <FINGERPRINT>
```

Keep a secure backup of the key and its revocation certificate outside CI.

### 2. Store the signing key in Bitwarden Secrets Manager

1. Create a dedicated Bitwarden Secrets Manager project (for example, `slipway-release`).
2. Add the secrets to that project and note each secret's UUID:
   - `RPM_GPG_PRIVATE_KEY`: the ASCII-armored private key block (or base64-encoded key)
   - `RPM_GPG_PASSPHRASE`: the key passphrase (optional if using a passphrase-less signing key)
3. Create a machine account (for example, `slipway-release-ci`) with **Can read** access to `slipway-release` only.
4. Create an access token for that machine account and copy it.

### 3. Configure the gated `release` GitHub Environment

In **Settings → Environments → New environment**, create an environment named `release`:

1. Under **Deployment branches and tags**, choose **Selected branches and tags**, then add a tag rule for `v*`. This prevents branch or pull-request workflows from using the environment.
2. Optionally add yourself under **Required reviewers** if you want to manually approve each run before it pulls the signing key from Bitwarden.
3. Add the environment **Secret**:
   - `BWS_ACCESS_TOKEN`: the Bitwarden machine account access token
4. Add the environment **Variables**:
   - `BWS_ID_RPM_GPG_PRIVATE_KEY`: UUID of the `RPM_GPG_PRIVATE_KEY` secret in Bitwarden
   - `BWS_ID_RPM_GPG_PASSPHRASE`: UUID of the `RPM_GPG_PASSPHRASE` secret in Bitwarden (leave unset only if the key has no passphrase)
   - `RPM_GPG_FINGERPRINT`: (optional, recommended) the 40-character hex fingerprint of the primary signing key; CI aborts if Bitwarden returns a different key

## Cutting a release

1. Update `[workspace.package].version` in `Cargo.toml` (and update `Cargo.lock`), then merge to `master`.
2. Create and publish a GitHub Release tagged `v<version>` targeting `master`:
   - Leave the release notes blank to let the workflow fill in the changelog from `.github/release.yml`, or write/edit your own notes (existing notes are preserved).
3. If required reviewers are enabled on `release`, approve the pending deployment in the Actions run.
4. Once the workflow completes, the release will contain:
   - `slipway-<version>-1.fc45.x86_64.rpm`
   - `slipway-<version>-1.fc45.x86_64.rpm.sigstore.json`
   - `RPM-GPG-KEY-slipway`
   - `SHA256SUMS`

## Building an unsigned RPM locally

To test packaging locally on a machine with Podman or Docker:

```sh
mkdir -p dist
podman run --rm --network=host \
  -v "$PWD:/src:ro" \
  -v "$PWD/dist:/out" \
  registry.fedoraproject.org/fedora:45 \
  bash /src/packaging/rpm/build-rpm.sh --version 0.1.0 --install-deps
```
