# OpenID conformance

Runs the [OpenID Foundation conformance suite](https://gitlab.com/openid/conformance-suite) against FerrisKey: the Basic OP plan, with discovery and static clients. The suite is pinned to `release-v5.3.6`.

```bash
docker compose -f conformance/docker-compose.yaml run --rm --build runner
docker compose -f conformance/docker-compose.yaml down -v
```

The first command builds the API image from the working tree. To test a published image instead, set `FERRISKEY_API_IMAGE=ghcr.io/ferriskey/ferriskey-api:latest` and drop `--build`.

The run fails on any failure or warning that `expected-failures.json` does not list, and on any listed entry that no longer happens. Each entry links the issue that tracks it: fixing the issue means removing its entries. `expected-skips.json` does the same for skipped modules.

While the stack is up, the suite's own report is at <https://localhost.emobix.co.uk:8443> (self-signed certificate). `conformance/results/` receives the export of each run.

## What the runner does

`runner/run.py` creates the `conformance` realm through the admin API (three clients, one user, secrets drawn at each run), starts the suite's `run-test-plan.py`, and plays the end user over HTTP: it follows the authorization request, posts the credentials to `login-actions/authenticate` and delivers the callback to the suite. No browser and no web app are involved.

Four modules ask for a screenshot (`oidcc-prompt-login`, `oidcc-max-age-1`, `oidcc-ensure-registered-redirect-uri`, `oidcc-ensure-request-object-with-redirect-uri`). The runner checks what the screenshot is meant to prove, a second login page or an error page that does not redirect, and only then uploads a one-pixel image. These modules end in `REVIEW`, which the suite does not count as a failure.

## Updating the suite

Change the image tag in `docker-compose.yaml`, and `SUITE_COMMIT` with the three checksums in `runner/Dockerfile`. Then run the plan and adjust `expected-failures.json` from the templates the run prints.
