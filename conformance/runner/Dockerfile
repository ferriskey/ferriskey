FROM python:3.13-slim@sha256:8ecf205d1da0963036b80808e1d91b2a92c6eb305ecf9e663b5b4934e33d0f1f

ARG SUITE_COMMIT=20a8e959e9502c3a48a04c895b06f17afcf9c02e

ADD --checksum=sha256:30bffed4f9796701eeb0d78a853010a9fdc16aad7e10a054a14f12bf19b4ef25 https://gitlab.com/openid/conformance-suite/-/raw/${SUITE_COMMIT}/scripts/run-test-plan.py /opt/suite/run-test-plan.py
ADD --checksum=sha256:660214cc6ca9b3c09297f61908a575db7b1552e8f44eecd5740d1c27fa2cfca8 https://gitlab.com/openid/conformance-suite/-/raw/${SUITE_COMMIT}/scripts/conformance.py /opt/suite/conformance.py
ADD --checksum=sha256:2b00870b2dc46f1d44d047c715c0ef6978f24ece97a4a9d3b48ceeea8d01830f https://gitlab.com/openid/conformance-suite/-/raw/${SUITE_COMMIT}/scripts/test_plan_parser.py /opt/suite/test_plan_parser.py

RUN mkdir /opt/suite/certs-keys && \
    pip install --no-cache-dir httpx==0.29.0 pyparsing==3.3.4

COPY run.py /opt/conformance/run.py

WORKDIR /work

ENTRYPOINT ["python", "/opt/conformance/run.py"]
