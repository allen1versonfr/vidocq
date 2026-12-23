"""Rebuild crates/vidocq-app/data from the libphonenumber files shipped with the
phonenumber crate. Usage: python scripts/phone-data.py <crate folder>  (needs Babel)"""

import gzip
import pathlib
import sys
import xml.etree.ElementTree as xml

from babel import Locale

assets = pathlib.Path(sys.argv[1]) / "assets"
target = pathlib.Path(__file__).parent.parent / "crates" / "vidocq-app" / "data"

for folder, name in (("geocoding", "phone_areas"), ("carrier", "phone_carriers")):
    rows = {}
    for path in (assets / folder / "en").glob("*.txt"):
        for line in path.read_text("utf-8").splitlines():
            prefix, _, label = line.partition("|")
            if prefix.isdigit() and label.strip():
                rows[prefix] = label.strip()
    text = "".join(f"{prefix}|{rows[prefix]}\n" for prefix in sorted(rows))
    (target / f"{name}.txt.gz").write_bytes(gzip.compress(text.encode(), 9, mtime=0))
    print(name, len(rows))

names = Locale("en").territories
lines = []
for territory in xml.parse(assets / "PhoneNumberMetadata.xml").getroot().iter("territory"):
    region = territory.get("id")
    if region in names and len(region) == 2:
        lines.append((names[region], region, territory.get("countryCode")))
lines.sort()
(target / "phone_countries.txt").write_text(
    "".join(f"{region}|{code}|{name}\n" for name, region, code in lines), "utf-8", newline="\n"
)
print("countries", len(lines))
