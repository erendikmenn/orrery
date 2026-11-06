# Campaign image inventory

These images are local test infrastructure, never published or shipped with orrery.
The campaign's D22 permits GPL/LGPL **system components in test images only**;
it does not relax the permissive-license rule for Rust, Python or JS dependencies.
No new application dependency is introduced by this image.

| Image | Use | License scope |
| --- | --- | --- |
| `rust:1.94.0-bookworm@sha256:365468470075493dc4583f47387001854321c5a8583ea9604b297e67f01c5a4f` | Build stage; Linux arm64 and amd64 | Rust primarily MIT/Apache-2.0, LLVM Apache-2.0 with LLVM exceptions, third-party compiler notices; Debian/buildpack system packages include GPL/LGPL. Test-only. |
| `debian:bookworm-slim@sha256:99c0b25c46d0214d5a2091092e7908907dcaecd6a962cde0ac700acee222b6f3` | Runtime stage; Linux arm64 and amd64 | Mixed Debian package licenses, including glibc LGPL and GNU utilities GPL. Test-only, never shipped. |
| `koalaman/shellcheck:v0.11.0@sha256:61862eba1fcf09a484ebcc6feea46f1782532571a34ed51fedf90dd25f925a8d` | Optional guard lint container | ShellCheck GPL-3.0; test tooling only, never in the runtime image. |

The multi-platform index digests were resolved with `docker buildx imagetools
inspect` on 2026-10-29. Updates must refresh both the Dockerfile and this inventory.
The smoke overlay reuses the repository's existing ClickHouse and Postgres images
from `deploy/docker-compose.yml`; ClickHouse is Apache-2.0 and Postgres uses the
PostgreSQL License, but their OS packages may include GPL/LGPL components too.
Those containers are test-only. SeaweedFS (Apache-2.0) is not started by the smoke.
Record the resolved dependency-image digests alongside a campaign run's manifest.

The robustness split stack also uses `chrislusf/seaweedfs:4.48` (Apache-2.0;
test-only OS components), alongside `clickhouse/clickhouse-server:26.8` and
`postgres:18-alpine` from the base Compose file. Every run records the actual
immutable image IDs. `faultproxy.Dockerfile` uses the same pinned Rust and
Debian bases listed above, builds only the independent harness proxy and runs
as UID/GID 10001. Its Bash control client and `getent` come from Debian; no new
application dependency or third-party fault-injection image is added.

Authoritative licensing references: [Rust copyright and third-party notices](https://github.com/rust-lang/rust/blob/main/COPYRIGHT),
[Rust image build scripts](https://github.com/rust-lang/docker-rust/blob/master/LICENSE-MIT),
[Debian package licensing](https://www.debian.org/legal/licenses/), and
[ShellCheck license](https://github.com/koalaman/shellcheck/blob/master/LICENSE).
The runtime retains `/usr/share/doc/*/copyright` from Debian. The CA bundle comes
from the pinned Rust builder; its certificates retain their respective issuers'
terms. These summaries are not a claim that an entire image has one license.

The security baseline uses
`ghcr.io/zaproxy/zaproxy:2.16.1@sha256:7840969c7c9fead565bf9734b12f49f6886db90b1d35b1f74d79710bbd081dab`
(multi-platform index resolved 2026-10-29). ZAP itself is
[Apache-2.0](https://github.com/zaproxy/zaproxy/blob/main/LICENSE); its Linux/Java
image contains system components under other licenses, allowed only as test
infrastructure by D22. The image is not shipped, runs without host credentials
or the Docker socket, and has capabilities dropped and memory/CPU limits.
The immutable pin is maintained in `security/zap/image.txt`.
