# Dev dependencies

External services required by the test suite run in a disposable local Kubernetes cluster managed by [ctlptl](https://github.com/tilt-dev/ctlptl) and [Tilt](https://tilt.dev/).

Currently this is just Garage, used as the S3-compatible backend for the `satori-storage` provider tests and integration tests.
More services can be added to the `Tiltfile` as needed.

## Files

- `ctlptl.yaml` — defines the `kind` cluster (`kind-satori-dev`) and maps host ports into the cluster.
- `Tiltfile` — deploys Garage into the cluster (exposed on `localhost:3900`).
- `Justfile` — `start`, `stop` and `status` recipes for the cluster and Tilt deployment.

## Usage

The Nix dev shell provides `ctlptl`, `kind`, `kubectl` and `tilt`.
A running Docker daemon is required by `kind`.

Create the cluster and deploy the dependencies once (from the repository root):

```bash
just -f dev-dependencies/Justfile start
```

Then run the tests from the repository root:

```bash
cargo test
```

Tear down the cluster when finished:

```bash
just -f dev-dependencies/Justfile stop
```

## Notes

- Garage is available at `http://localhost:3900` with access key `garageadmin`, secret key `garageadminsecret` and region `garage`.
- `SATORI_GARAGE_ENDPOINT` can be set to override the endpoint used by the test helpers.
- The Tilt UI is served at `http://localhost:10350` while `tilt up` is running.
