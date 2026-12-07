## Downloads

| Platform | File |
|---|---|
| **Linux (x86_64)** | [amaru-{{projectVersion}}-x86_64-unknown-linux-gnu.tar.gz](https://github.com/amaru-oss/amaru-light/releases/download/{{tagName}}/amaru-{{projectVersion}}-x86_64-unknown-linux-gnu.tar.gz) |
| **Linux (aarch64)** | [amaru-{{projectVersion}}-aarch64-unknown-linux-gnu.tar.gz](https://github.com/amaru-oss/amaru-light/releases/download/{{tagName}}/amaru-{{projectVersion}}-aarch64-unknown-linux-gnu.tar.gz) |
| **macOS (Apple Silicon)** | [amaru-{{projectVersion}}-aarch64-apple-darwin.tar.gz](https://github.com/amaru-oss/amaru-light/releases/download/{{tagName}}/amaru-{{projectVersion}}-aarch64-apple-darwin.tar.gz) |
| **macOS (x86_64)** | [amaru-{{projectVersion}}-x86_64-apple-darwin.tar.gz](https://github.com/amaru-oss/amaru-light/releases/download/{{tagName}}/amaru-{{projectVersion}}-x86_64-apple-darwin.tar.gz) |

Each archive has an installer: unpack it and run `./install.sh`
([INSTALL.md](https://github.com/amaru-oss/amaru-light/blob/{{tagName}}/packaging/INSTALL.md)).
`checksums_sha256.txt` lists the SHA-256 of every file.

### Container image

The base image for linux/amd64 and linux/arm64. Derive your project's bot
image from it ([docs](https://amaru-oss.github.io/docs/amaru-light/operate/run-in-container)).

```
podman pull ghcr.io/amaru-oss/amaru-light:{{tagName}}
```

---

## Changelog

{{changelogChanges}}
{{changelogContributors}}
