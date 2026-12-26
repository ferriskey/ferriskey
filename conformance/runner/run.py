import json
import os
import re
import secrets
import subprocess
import sys
import time
import traceback
from urllib.parse import parse_qsl, urljoin, urlsplit

import httpx

OP_URL = os.environ.get("FERRISKEY_URL", "http://ferriskey:3333").rstrip("/")
SUITE_URL = os.environ.get("CONFORMANCE_SERVER", "https://localhost.emobix.co.uk:8443").rstrip("/")
ADMIN_USERNAME = os.environ.get("ADMIN_USERNAME", "admin")
ADMIN_PASSWORD = os.environ.get("ADMIN_PASSWORD", "admin")
EXPECTED_DIR = os.environ.get("EXPECTED_DIR", "/conformance")
RESULTS_DIR = os.environ.get("RESULTS_DIR", "/results")

REALM = "conformance"
ALIAS = "ferriskey"
REALM_URL = f"{OP_URL}/realms/{REALM}"
LOGIN_PAGE_PATH = f"/realms/{REALM}/authentication/login"
PLAN = "oidcc-basic-certification-test-plan[server_metadata=discovery][client_registration=static_client]"
END_USER = {
    "username": "alice",
    "firstname": "Alice",
    "lastname": "Conformance",
    "email": "alice@conformance.test",
    "email_verified": True,
}
END_USER_ATTRIBUTES = {
    "phone_number": "+33123456789",
    "address": "1 rue de la Paix, 75002 Paris, France",
}
CLIENTS = {
    "client": "client_secret_basic",
    "client2": "client_secret_basic",
    "client_secret_post": "client_secret_post",
}
SCOPES_OFF_BY_DEFAULT = ["profile", "email", "roles", "organization"]
SCOPES_ON_REQUEST = ["profile", "email", "address", "phone"]
PAGE_A_SCREENSHOT_MUST_SHOW = {
    "ExpectSecondLoginPage": "login-page",
    "ExpectRedirectUriErrorPage": "redirect-uri-error-page",
}
ONE_PIXEL_PNG = (
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGBgAAAABQABh6FO1AAAAABJRU5ErkJggg=="
)
IMPLICIT_SUBMIT_URL = re.compile(r"xhr\.open\('POST',\s*\"([^\"]+)\"")


def wait_until_up(url):
    deadline = time.monotonic() + 300
    while True:
        try:
            if httpx.get(url, verify=False, timeout=5).status_code == 200:
                return
        except httpx.HTTPError:
            pass
        if time.monotonic() > deadline:
            sys.exit(f"{url} did not answer 200 within 300 seconds")
        time.sleep(2)


def created(response):
    if response.status_code >= 300:
        sys.exit(f"{response.request.method} {response.request.url}: {response.status_code} {response.text}")
    return response.json()


def seed_realm():
    token = created(
        httpx.post(
            f"{OP_URL}/realms/master/protocol/openid-connect/token",
            data={
                "grant_type": "password",
                "client_id": "admin-cli",
                "username": ADMIN_USERNAME,
                "password": ADMIN_PASSWORD,
            },
        )
    )["access_token"]
    admin = httpx.Client(headers={"Authorization": f"Bearer {token}"}, timeout=30)

    admin.delete(f"{OP_URL}/realms/{REALM}")
    created(admin.post(f"{OP_URL}/realms", json={"name": REALM}))

    scope_ids = {scope["name"]: scope["id"] for scope in created(admin.get(f"{REALM_URL}/client-scopes"))["data"]}

    plan_config = {
        "alias": ALIAS,
        "description": "FerrisKey, basic OP plan",
        "server": {"discoveryUrl": f"{REALM_URL}/.well-known/openid-configuration"},
    }
    for role, auth_method in CLIENTS.items():
        client_id = f"conformance-{role.replace('_', '-')}"
        secret = secrets.token_urlsafe(32)
        client = created(
            admin.post(
                f"{REALM_URL}/clients",
                json={
                    "client_id": client_id,
                    "name": client_id,
                    "client_type": "confidential",
                    "protocol": "openid-connect",
                    "enabled": True,
                    "public_client": False,
                    "service_account_enabled": False,
                    "direct_access_grants_enabled": False,
                    "require_pkce": False,
                    "token_endpoint_auth_method": auth_method,
                    "secret": secret,
                },
            )
        )
        created(
            admin.post(
                f"{REALM_URL}/clients/{client['id']}/redirects",
                json={"value": f"{SUITE_URL}/test/a/{ALIAS}/callback", "enabled": True},
            )
        )
        for scope in SCOPES_OFF_BY_DEFAULT:
            admin.delete(f"{REALM_URL}/clients/{client['id']}/default-client-scopes/{scope_ids[scope]}")
        for scope in SCOPES_ON_REQUEST:
            created(admin.put(f"{REALM_URL}/clients/{client['id']}/optional-client-scopes/{scope_ids[scope]}"))
        plan_config[role] = {"client_id": client_id, "client_secret": secret}

    user = created(admin.post(f"{REALM_URL}/users", json=END_USER))["data"]
    created(admin.put(f"{REALM_URL}/users/{user['id']}/attributes", json={"attributes": END_USER_ATTRIBUTES}))
    password = f"{secrets.token_urlsafe(24)}!aA1"
    created(
        admin.put(
            f"{REALM_URL}/users/{user['id']}/reset-password",
            json={"credential_type": "password", "temporary": False, "value": password},
        )
    )

    with open("basic-op.json", "w") as config_file:
        json.dump(plan_config, config_file)
    return password


class EndUser:
    def __init__(self, suite, module_id, password):
        self.suite = suite
        self.module_id = module_id
        self.password = password
        self.browser = httpx.Client(verify=False, timeout=30, follow_redirects=False)

    def next_request(self):
        module = self.suite.get(f"/api/runner/{self.module_id}").json()
        requests = module.get("browser", {}).get("urlsWithMethod", [])
        return requests[0] if requests else None

    def awaited_screenshot(self):
        log = self.suite.get(f"/api/log/{self.module_id}").json()
        return next((entry for entry in log if entry.get("upload")), None)

    def visit(self, request):
        screenshot = self.awaited_screenshot()
        self.suite.post(f"/api/runner/browser/{self.module_id}/visit", params={"url": request["url"]})

        pages_seen = self.follow(request)
        print(f"{self.module_id}: {request['method']} {request['url']} -> {', '.join(pages_seen)}", flush=True)

        if screenshot and PAGE_A_SCREENSHOT_MUST_SHOW.get(screenshot["src"]) in pages_seen:
            self.suite.post(
                f"/api/log/{self.module_id}/images/{screenshot['upload']}",
                content=ONE_PIXEL_PNG,
                headers={"Content-Type": "text/plain"},
            ).raise_for_status()

    def follow(self, request):
        target = urlsplit(request["url"])
        if request["method"] == "POST":
            response = self.browser.post(target._replace(query="").geturl(), data=dict(parse_qsl(target.query)))
        else:
            response = self.browser.get(request["url"])

        pages_seen = []
        for _ in range(20):
            if not response.is_redirect:
                if response.status_code >= 500:
                    raise RuntimeError(f"{response.request.method} {response.url}: {response.status_code} {response.text}")
                pages_seen.append("error-page" if response.status_code >= 400 else f"page-{response.status_code}")
                return pages_seen

            location = urljoin(str(response.url), response.headers["location"])
            if location.startswith(SUITE_URL):
                self.land_on_suite(location)
                pages_seen.append("suite")
                return pages_seen
            if urlsplit(location).path == LOGIN_PAGE_PATH:
                login_error = dict(parse_qsl(urlsplit(location).query)).get("login_error")
                if login_error is not None:
                    refuses_redirect_uri = "redirect uri" in login_error.lower()
                    pages_seen.append("redirect-uri-error-page" if refuses_redirect_uri else "error-page")
                    return pages_seen
                pages_seen.append("login-page")
                location = self.sign_in(location)
                if location.startswith(SUITE_URL):
                    self.land_on_suite(location)
                    pages_seen.append("suite")
                    return pages_seen
            response = self.browser.get(location)
        raise RuntimeError(f"more than 20 redirects from {request['url']}")

    def sign_in(self, login_page):
        client_id = dict(parse_qsl(urlsplit(login_page).query))["client_id"]
        response = self.browser.post(
            f"{REALM_URL}/login-actions/authenticate",
            params={"client_id": client_id},
            json={"username": END_USER["username"], "password": self.password},
        )
        outcome = response.json() if response.status_code == 200 else {}
        if not outcome.get("url"):
            raise RuntimeError(f"sign-in did not return to the client: {response.status_code} {response.text}")
        return outcome["url"]

    def land_on_suite(self, location):
        page = self.suite.get(location)
        submit_url = IMPLICIT_SUBMIT_URL.search(page.text)
        if not submit_url:
            return
        fragment = urlsplit(location).fragment
        self.suite.post(
            submit_url.group(1).replace("\\/", "/"),
            content=f"#{fragment}" if fragment else "",
            headers={"Content-Type": "text/plain"},
        )


def play_end_user(suite, runner, password):
    end_users = {}
    abandoned = set()
    failures = []
    while runner.poll() is None:
        for module_id in suite.get("/api/runner/running").json():
            if module_id in abandoned:
                continue
            end_user = end_users.setdefault(module_id, EndUser(suite, module_id, password))
            try:
                request = end_user.next_request()
                if request:
                    end_user.visit(request)
            except Exception:
                failures.append(f"{module_id}: {traceback.format_exc()}")
                abandoned.add(module_id)
                suite.delete(f"/api/runner/{module_id}")
        time.sleep(0.2)
    return failures


def main():
    wait_until_up(f"{OP_URL}/realms/master/.well-known/openid-configuration")
    wait_until_up(f"{SUITE_URL}/api/server")
    password = seed_realm()

    runner = subprocess.Popen(
        [
            sys.executable,
            "/opt/suite/run-test-plan.py",
            "--verbose",
            "--export-dir",
            RESULTS_DIR,
            "--expected-failures-file",
            f"{EXPECTED_DIR}/expected-failures.json",
            "--expected-skips-file",
            f"{EXPECTED_DIR}/expected-skips.json",
            PLAN,
            "basic-op.json",
        ],
        env={**os.environ, "CONFORMANCE_SERVER": f"{SUITE_URL}/", "CONFORMANCE_DEV_MODE": "1"},
    )
    suite = httpx.Client(base_url=SUITE_URL, verify=False, timeout=30)
    failures = play_end_user(suite, runner, password)

    for failure in failures:
        print(failure, file=sys.stderr)
    sys.exit(1 if failures else runner.returncode)


if __name__ == "__main__":
    main()
