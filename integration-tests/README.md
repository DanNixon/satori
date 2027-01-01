# Integration test environment

This directory contains a self-contained local Kubernetes environment for the
`satori-integration-tests` end-to-end tests. It is separate from
`dev-dependencies/`, which only provides Garage for unit tests.

The cluster runs Garage, camera simulators, agents, the event processor and an
S3-backed archiver. Images are built from the Nix container-image packages and
loaded into kind by Tilt.

## Files

- `ctlptl.yaml` — defines the `kind` cluster (`kind-satori-integration-tests`)
  and maps Garage's NodePort to `localhost:3900`.
- `Tiltfile` — builds the component images and deploys the whole stack, plus
  creates the fixed `satori-integration` Garage bucket.
- `Justfile` — `start`, `up`, `stop` and `status` recipes.

## Usage

From the repository root, with the Nix dev shell active:

```bash
# Bring up the cluster and wait for the whole stack to be healthy
just -f integration-tests/Justfile start

# Run the integration tests
cargo test -p satori-integration-tests integration_tests -- --ignored --test-threads=1

# Tear the cluster down
just -f integration-tests/Justfile stop
```

`just -f integration-tests/Justfile up` leaves Tilt running with its UI for
development.

## Ports and endpoints

- Event processor HTTP API: `http://localhost:8000`
- Event processor metrics: `http://localhost:9090/metrics`
- Simulated camera 1 agent: `http://localhost:8001`
- Simulated camera 2 agent: `http://localhost:8002`
- Garage S3 API: `http://localhost:3900` (bucket `satori-integration`,
  credentials `garageadmin` / `garageadminsecret`, region `garage`)

The integration tests clear the fixed bucket before each test. Video files and
event processor state use pod-local `emptyDir` volumes, so everything resets
when the cluster is recreated.
