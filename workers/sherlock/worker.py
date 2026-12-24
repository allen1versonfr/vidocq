import contextlib
from datetime import datetime, timezone
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import re
from html.parser import HTMLParser
from time import monotonic
from urllib.parse import parse_qsl, unquote, urlsplit

import requests
from pathlib import Path
import sys

import sherlock_project
from sherlock_project.notify import QueryNotify
from sherlock_project.result import QueryStatus
from sherlock_project.sherlock import sherlock
from sherlock_project.sites import SitesInformation


CONNECT_TIMEOUT_SECONDS = 5
READ_TIMEOUT_SECONDS = 12
# Sites that answer wrongly or that nobody misses. See docs/REMOVED_SITES.md.
REMOVED = frozenset(json.loads((Path(__file__).parent / "removed.json").read_text(encoding="utf-8")))


def request_timeout(configured):
    return min(configured, CONNECT_TIMEOUT_SECONDS), min(configured, READ_TIMEOUT_SECONDS)


def execute(request, emit=None):
    catalog_path = Path(sherlock_project.__file__).parent / "resources" / "data.json"
    catalog = {
        site.name: site.information
        for site in SitesInformation(str(catalog_path), honor_exclusions=False)
        if not site.is_nsfw and site.name not in REMOVED
    }
    if request.get("health"):
        return {
            "version": sherlock_project.__version__,
            "platforms": sorted(catalog, key=str.casefold),
            "network_policy": {
                "connect_timeout_cap_seconds": CONNECT_TIMEOUT_SECONDS,
                "read_timeout_cap_seconds": READ_TIMEOUT_SECONDS,
                "automatic_retries": 0,
                "redirect_profile_guard": True,
            },
        }
    if request.get("fixture"):
        from unittest.mock import patch
        import requests

        def respond(session, method, url, **kwargs):
            if request.get("fixture_stall") and "gitlab.com" in (url or ""):
                __import__("time").sleep(60)
            response = requests.Response()
            response.status_code = 200
            response.url = url
            response._content = b"<html>Offline fixture profile</html>"
            response._content_consumed = True
            response.elapsed = __import__("datetime").timedelta()
            return response

        with patch.object(requests.Session, "request", respond):
            return search(request, catalog, emit)
    return search(request, catalog, emit)


def classify(status, http_status):
    if status == QueryStatus.ILLEGAL:
        return "unsupported_username"
    if status == QueryStatus.WAF:
        return "blocked"
    if not isinstance(http_status, int):
        return "network_error"
    if http_status in (401, 403, 407, 451, 999):
        return "blocked"
    if http_status == 429:
        return "rate_limited"
    if http_status in (405, 501):
        return "unsupported_method"
    if http_status in (408, 425) or http_status >= 500:
        return "unavailable"
    if http_status in (404, 410):
        return "not_found"
    if status == QueryStatus.CLAIMED and 200 <= http_status < 300:
        return "match"
    if status == QueryStatus.AVAILABLE:
        return "not_found"
    return "indeterminate"


class ProfileMetadata(HTMLParser):
    def __init__(self):
        super().__init__()
        self.values = {}

    def handle_starttag(self, tag, attrs):
        if tag == "meta":
            fields = dict(attrs)
            if fields.get("property") in ("og:url", "og:title"):
                self.values[fields["property"]] = fields.get("content") or ""


def instagram_outcome(response, username):
    code = response.status_code
    if 300 <= code < 400:
        location = urlsplit(response.headers.get("Location", "")).path
        if location.startswith(("/accounts/login", "/challenge/")):
            return "blocked"
        return "indeterminate"
    if code != 200:
        return classify(QueryStatus.UNKNOWN, code)
    metadata = ProfileMetadata()
    metadata.feed(response.text)
    url = urlsplit(metadata.values.get("og:url", ""))
    label = metadata.values.get("og:title", "")
    if (url.scheme == "https" and url.netloc in {"www.instagram.com", "instagram.com"}
            and url.path.casefold() == f"/{username.casefold()}/"
            and f"(@{username.casefold()})" in label.casefold()
            and re.search(r'"profile_id"\s*:\s*"\d+"', response.text)):
        return "match"
    return "indeterminate"


def instagram_check(username, timeout):
    if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9._]{0,29}", username):
        return "unsupported_username", None, ""
    url = f"https://www.instagram.com/{username}/"
    try:
        response = requests.get(url, timeout=request_timeout(timeout), allow_redirects=False)
        return instagram_outcome(response, username), response.status_code, url
    except requests.Timeout:
        return "request_timeout", None, url
    except requests.RequestException:
        return "network_error", None, url


def profile_redirect_outcome(response, username):
    """Reject redirected successes whose destination lacks the requested handle."""
    if not response.history:
        return "match"
    original = urlsplit(response.history[0].url or "")
    final = urlsplit(response.url or "")
    if not final.hostname:
        return "indeterminate"
    path = unquote(final.path).strip("/").casefold()
    if any(part in {"login", "signin", "sign-in", "challenge"} for part in path.split("/")):
        return "blocked"
    if (original.hostname or "").removeprefix("www.") == final.hostname.removeprefix("www.") and original.path.rstrip("/") == final.path.rstrip("/") and original.query == final.query:
        return "match"
    handle = username.casefold()
    segments = [part.lstrip("@") for part in path.split("/")]
    if "search" in segments:
        return "indeterminate"
    identifiers = segments + [value.casefold().lstrip("@") for _, value in parse_qsl(final.query)]
    # A username subdomain must already be the scope of the original request.
    host_parts = final.hostname.split(".")
    if original.hostname == final.hostname and len(host_parts) >= 3 and not original.path.strip("/"):
        identifiers.append(host_parts[0].casefold())
    # A bare homepage, search page, or unrelated destination cannot substantiate the claim.
    if handle not in identifiers:
        return "indeterminate"
    if (original.hostname or "").removeprefix("www.") != final.hostname.removeprefix("www."):
        return "indeterminate"
    return "match"


def check_site(username, name, site, timeout):
    started = monotonic()
    checked_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    if name == "Instagram":
        outcome, http_status, url = instagram_check(username, timeout)
    else:
        probe_site = dict(site)
        result = sherlock(
            username, {name: probe_site}, QueryNotify(), timeout=request_timeout(timeout)
        )[name]
        raw_status = result.get("http_status")
        http_status = raw_status if isinstance(raw_status, int) else None
        status = result["status"]
        outcome = classify(status.status, http_status)
        if outcome == "network_error" and status.context == "Timeout Error":
            outcome = "request_timeout"
        url = result["url_user"]
        if outcome == "match" and "request_future" in probe_site:
            response = probe_site["request_future"].result()
            outcome = profile_redirect_outcome(response, username)

    check = {
        "platform": name, "username": username, "outcome": outcome,
        "http_status": http_status, "elapsed_seconds": round(monotonic() - started, 3),
        "checked_at": checked_at, "source_url": url or None,
    }
    if name == "Instagram":
        check["probe"] = "instagram_public_page"
    profile = {"platform": name, "username": username, "url": url} if outcome == "match" else None
    return check, profile


def search(request, catalog, emit=None):
    wanted = {name.casefold() for name in request["platforms"]}
    sites = {name: site for name, site in catalog.items()
             if not wanted or name.casefold() in wanted}
    if not sites or wanted - {name.casefold() for name in sites}:
        raise ValueError("Unknown platform or empty catalog")
    usernames = request["usernames"]
    if emit:
        emit({"planned_checks": len(usernames) * len(sites)})

    profiles = []
    checks = []
    with ThreadPoolExecutor(max_workers=min(20, len(sites))) as executor:
        for username in usernames:
            futures = {
                executor.submit(check_site, username, name, site, request["timeout_seconds"]): name
                for name, site in sites.items()
            }
            for future in as_completed(futures):
                try:
                    check, profile = future.result()
                except Exception as error:
                    check = {"platform": futures[future], "username": username,
                             "outcome": "worker_error", "http_status": None,
                             "error_type": type(error).__name__}
                    profile = None
                checks.append(check)
                if profile is not None:
                    profiles.append(profile)
                if emit:
                    emit({"check": check, "profile": profile})
    unavailable = sum(check["outcome"] not in ("match", "not_found") for check in checks)
    return {"profiles": profiles, "unavailable": unavailable, "checks": checks}


if __name__ == "__main__":
    try:
        request = json.load(sys.stdin)
        wire = sys.stdout

        def emit_event(event):
            print(json.dumps(event), file=wire, flush=True)

        with contextlib.redirect_stdout(sys.stderr):
            response = execute(request, emit_event if request.get("stream") else None)
        emit_event(response)
    except Exception as error:
        print(json.dumps({"error": str(error)}), flush=True)
        sys.exit(1)
