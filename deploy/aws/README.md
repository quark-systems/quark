# Quark on AWS

CloudFormation stacks and scripts that stand up Quark's control plane and data planes, and take them down. Read [docs/engine/remote-aws.md](../../docs/engine/remote-aws.md) first.

- `stacks/`: `network.yaml`, `control.yaml`, `dataplane.yaml`
- `scripts/`: `up.sh`, `down.sh`, `node-image.sh`, `probe.sh` (settings in `lib.sh`)
- `control/Dockerfile`: the quark-control image
- `node/`: what the node image is baked from
- `probe/`: the default-deny probe and its table of flows
