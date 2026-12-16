import contextlib
import json
import re
from html.parser import HTMLParser
from urllib.parse import urlsplit

import requests
from pathlib import Path
import sys

import sherlock_project
from sherlock_project.notify import QueryNotify
from sherlock_project.result import QueryStatus
from sherlock_project.sherlock import sherlock
from sherlock_project.sites import SitesInformation


def execute(request):
    catalog_path = Path(sherlock_project.__file__).parent / "resources" / "data.json"
    catalog = {
        site.name: site.information
        for site in SitesInformation(str(catalog_path), honor_exclusions=False)
        if not site.is_nsfw
    }
    if request.get("health"):
        return {"version": sherlock_project.__version__, "platforms": sorted(catalog, key=str.casefold)}
    if request.get("fixture"):
        from unittest.mock import patch
        import requests

        def respond(session, method, url, **kwargs):
            response = requests.Response()
            response.status_code = 200
            response.url = url
            response._content = b"<html>Offline fixture profile</html>"
            response._content_consumed = True
            response.elapsed = __import__("datetime").timedelta()
            return response

        with patch.object(requests.Session, "request", respond):
            return search(request, catalog)
    return search(request, catalog)


def classify(status, http_status):
    if status == QueryStatus.ILLEGAL:
        return "unsupported_username"
    if status == QueryStatus.WAF:
        return "blocked"
    if not isinstance(http_status, int):
        return "network_error"
    if http_status in (401, 403, 407, 451):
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
        response = requests.get(url, timeout=min(timeout, 20), allow_redirects=False)
        return instagram_outcome(response, username), response.status_code, url
    except requests.RequestException:
        return "network_error", None, url


def search(request, catalog):
    wanted = {name.casefold() for name in request["platforms"]}
    sites = {name: site for name, site in catalog.items()
             if not wanted or name.casefold() in wanted}
    if not sites or wanted - {name.casefold() for name in sites}:
        raise ValueError("Unknown platform or empty catalog")
    profiles = []
    inactive = 0
    checks = []
    check_instagram = sites.pop("Instagram", None) is not None
    for username in request["usernames"]:
        if check_instagram:
            outcome, http_status, url = instagram_check(username, request["timeout_seconds"])
            checks.append({
                "platform": "Instagram", "username": username, "outcome": outcome,
                "http_status": http_status, "probe": "instagram_public_page",
            })
            if outcome == "match":
                profiles.append({"platform": "Instagram", "username": username, "url": url})
            elif outcome != "not_found":
                inactive += 1
        if not sites:
            continue
        results = sherlock(username, sites, QueryNotify(), timeout=request["timeout_seconds"])
        for name, result in results.items():
            status = result["status"].status
            http_status = result.get("http_status")
            outcome = classify(status, http_status)
            checks.append({
                "platform": name,
                "username": username,
                "outcome": outcome,
                "http_status": http_status if isinstance(http_status, int) else None,
            })
            if outcome == "match":
                profiles.append({"platform": name, "username": username, "url": result["url_user"]})
            elif outcome != "not_found":
                inactive += 1
    return {"profiles": profiles, "unavailable": inactive, "checks": checks}


if __name__ == "__main__":
    try:
        request = json.load(sys.stdin)
        with contextlib.redirect_stdout(sys.stderr):
            response = execute(request)
        print(json.dumps(response))
    except Exception as error:
        print(json.dumps({"error": str(error)}))
        sys.exit(1)
