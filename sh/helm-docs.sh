#!/bin/bash

set -e

bash -c "docker run --rm -v $(pwd):/helm-docs -u $(id -u) jnorwood/helm-docs:v1.14.2"
git diff --exit-code --quiet -- charts/ferriskey/README.md
git diff --exit-code --quiet -- charts/ferriskey-operator/README.md
