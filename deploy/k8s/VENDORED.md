# quark8s in Quark

This directory is a one-time copy of [quark8s](https://github.com/jessegoodier/quark8s) (MIT, `LICENSE` here) at commit
`52cdb7b`, taken with `git archive` so only tracked files came over. From here on it is Quark's own code and diverges.
A copy rather than a `git subtree`: Quark squash-merges and checks every commit for a DCO sign-off, so upstream
history could not be kept anyway.

Left out of the copy: `website/` (quark8s's own site), `.github/` (its CI), `.vscode/` and `.envrc`.

Changed so it runs beside a quark8s cluster on the same Mac, in another Colima VM:

| | quark8s | here |
|---|---|---|
| kind cluster / kubectl context | `quark8s` / `kind-quark8s` | `quark` / `kind-quark` |
| Colima profile (macOS) | `quark8s-kind` | `quark-kind` |
| Local registry | `localhost:5001` | `localhost:5002` (`QUARK_K8S_REGISTRY_PORT`) |
| `just kind-open` | `http://localhost:8080` | `http://localhost:8090` (`QUARK8S_PORT`) |
| moto port-forward | 15000 | 15010 |
| Cache | `~/.cache/quark8s` | `~/.cache/quark-k8s` |

The workspace image builds Quark from this checkout, uncommitted changes included, instead of from
`github.com/quark-systems/quark` at `main`: `scripts/kind.py` stages the checkout and passes it to the image build as
the `quark-src` build context (`images/base/Containerfile`). The image tag carries the Quark commit.

Everything else is quark8s as it was. The plan for what changes next is the Quark on Kubernetes spec (phases 1 to 7).
