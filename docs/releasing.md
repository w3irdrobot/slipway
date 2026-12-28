# Releasing Slipway

Publishing a GitHub Release runs [`.github/workflows/release.yml`](../.github/workflows/release.yml), which:

1. Verifies the release tag (`vX.Y.Z` or `vX.Y.Z-prerelease`) matches `[workspace.package].version` in [`Cargo.toml`](../Cargo.toml).
2. Populates the release body with GitHub's generated changelog (using [`.github/release.yml`](../.github/release.yml)) if the release notes were left blank.
3. Builds and GPG-signs the Fedora 45 `x86_64` RPM inside a digest-pinned Fedora 45 container via [`packaging/rpm/build-rpm.sh`](../packaging/rpm/build-rpm.sh) and [`packaging/rpm/slipway.spec`](../packaging/rpm/slipway.spec), using signing secrets scoped to the gated `release` GitHub Environment.
4. Generates a Sigstore SLSA build provenance attestation (`actions/attest`) for the signed RPM and saves the `.sigstore.json` bundle.
5. Uploads the signed `.rpm`, `.sigstore.json` bundle, `RPM-GPG-KEY-slipway`, and `SHA256SUMS` to the GitHub Release.

All GitHub Actions in `.github/workflows/` are pinned to full commit SHAs and kept current by [`.github/dependabot.yml`](../.github/dependabot.yml).

## One-time setup

The RPM signing key and optional passphrase are stored as GitHub Actions secrets scoped strictly to the `release` GitHub Environment (not as repository-wide secrets).

### 1. Create a dedicated RPM signing key

On a trusted machine, generate a dedicated OpenPGP signing key for Slipway releases:

```sh
gpg --quick-generate-key "Slipway Release <your-email@example.com>" ed25519 sign 2y
gpg --list-secret-keys --keyid-format long
```

Note the 40-character primary key fingerprint, then export the private key base64-encoded on a single line for clean pasting into GitHub Secrets (protect it with a passphrase when prompted during generation):

```sh
gpg --armor --export-secret-keys <FINGERPRINT> | base64 -w0
```

Keep a secure backup of the key and its revocation certificate outside CI.

### 2. Configure the gated `release` GitHub Environment

In **Settings → Environments → New environment**, create an environment named `release`:

1. Under **Deployment branches and tags**, choose **Selected branches and tags**, then add a tag rule for `v*`. This prevents branch or pull-request workflows from accessing the signing secrets.
2. Optionally add yourself under **Required reviewers** if you want to manually approve each run before it can access the signing secrets.
3. Add the environment **Secrets**:
   - `RPM_GPG_PRIVATE_KEY`: the base64-encoded private key from step 1 (raw ASCII-armored keys are also supported)
   - `RPM_GPG_PASSPHRASE`: the key passphrase (optional; omit only if the key has no passphrase)
4. Add the environment **Variable**:
   - `RPM_GPG_FINGERPRINT`: (optional, recommended) the 40-character hex fingerprint of the primary signing key; CI aborts if the secret contains a different key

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
