import contextlib
import json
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
        return {"version": "0.16.0", "platforms": sorted(catalog, key=str.casefold)}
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


def search(request, catalog):
    wanted = {name.casefold() for name in request["platforms"]}
    sites = {name: site for name, site in catalog.items()
             if not wanted or name.casefold() in wanted}
    if not sites or wanted - {name.casefold() for name in sites}:
        raise ValueError("Unknown platform or empty catalog")
    profiles = []
    inactive = 0
    for username in request["usernames"]:
        results = sherlock(username, sites, QueryNotify(), timeout=request["timeout_seconds"])
        for name, result in results.items():
            status = result["status"].status
            if status == QueryStatus.CLAIMED:
                profiles.append({"platform": name, "username": username, "url": result["url_user"]})
            elif status != QueryStatus.AVAILABLE:
                inactive += 1
    return {"profiles": profiles, "unavailable": inactive}


if __name__ == "__main__":
    try:
        request = json.load(sys.stdin)
        with contextlib.redirect_stdout(sys.stderr):
            response = execute(request)
        print(json.dumps(response))
    except Exception as error:
        print(json.dumps({"error": str(error)}))
        sys.exit(1)
