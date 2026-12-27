#!/usr/bin/env python3
"""Copies the brand logos Firdock shows for container images into ui/assets/logos and writes
ui/src/logos.rs. For each logo it takes, in order:
  1. SVG Logos (@iconify-json/logos, CC0): full colour
  2. Devicon (@iconify-json/devicon, MIT): full colour
  3. Simple Icons (simple-icons, CC0): one colour, drawn on the brand colour

Usage: scripts/gen-logos.py <simple-icons dir> <@iconify-json/logos dir> <@iconify-json/devicon dir>
(Get the last two with `npm pack @iconify-json/logos @iconify-json/devicon` and untar them.)"""
import json, os, shutil, sys

SRC, LOGOS_PKG, DEVICON_PKG = sys.argv[1:4]
ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
OUT = os.path.join(ROOT, "ui/assets/logos")

# Image name (Docker Hub repo, without the org) → Simple Icons slug. Prefix match, longest first.
IMAGES = {
    "postgres": "postgresql", "postgis": "postgresql", "timescaledb": "postgresql", "pgvector": "postgresql",
    "mysql": "mysql", "percona": "mysql", "mariadb": "mariadb", "mongo": "mongodb", "redis": "redis",
    "couchdb": "apachecouchdb", "cassandra": "apachecassandra", "neo4j": "neo4j", "influxdb": "influxdb",
    "clickhouse": "clickhouse", "elasticsearch": "elasticsearch", "opensearch": "opensearch", "kibana": "kibana",
    "logstash": "logstash", "meilisearch": "meilisearch", "typesense": "typesense", "qdrant": "qdrant",
    "nginx": "nginx", "openresty": "nginx", "caddy": "caddy", "traefik": "traefikproxy", "httpd": "apache",
    "haproxy": "haproxy", "envoy": "envoyproxy", "rabbitmq": "rabbitmq", "kafka": "apachekafka",
    "cp-kafka": "apachekafka", "zookeeper": "apache", "nats": "natsdotio", "mosquitto": "eclipsemosquitto",
    "minio": "minio", "grafana": "grafana", "prometheus": "prometheus", "loki": "grafana", "jaeger": "jaeger",
    "keycloak": "keycloak", "vault": "vault", "consul": "consul", "localstack": "localstack",
    "node": "nodedotjs", "bun": "bun", "deno": "deno", "python": "python", "golang": "go", "rust": "rust",
    "ruby": "ruby", "php": "php", "openjdk": "openjdk", "eclipse-temurin": "eclipseadoptium",
    "amazoncorretto": "openjdk", "maven": "apachemaven", "gradle": "gradle", "dotnet": "dotnet", "aspnet": "dotnet",
    "elixir": "elixir", "erlang": "erlang", "julia": "julia", "swift": "swift", "perl": "perl", "r-base": "r",
    "alpine": "alpinelinux", "ubuntu": "ubuntu", "debian": "debian", "fedora": "fedora", "archlinux": "archlinux",
    "rockylinux": "rockylinux", "almalinux": "almalinux", "opensuse": "opensuse", "centos": "centos",
    "busybox": "linux", "docker": "docker", "registry": "docker", "portainer": "portainer",
    "wordpress": "wordpress", "ghost": "ghost", "drupal": "drupal", "joomla": "joomla", "nextcloud": "nextcloud",
    "gitlab": "gitlab", "gitea": "gitea", "jenkins": "jenkins", "sonarqube": "sonarqubeserver", "n8n": "n8n",
    "metabase": "metabase", "directus": "directus", "strapi": "strapi", "hasura": "hasura", "supabase": "supabase",
    "appwrite": "appwrite", "pocketbase": "pocketbase", "sentry": "sentry", "ollama": "ollama", "adminer": "adminer",
    "jupyter": "jupyter", "selenium": "selenium", "playwright": "playwright", "cypress": "cypress",
    "memcached": None, "mailpit": None, "mailhog": None,
}
# Official base images set these; a locally built image inherits them, which tells its language.
ENV = {"GOLANG_VERSION": "go", "NODE_VERSION": "nodedotjs", "BUN_VERSION": "bun", "DENO_VERSION": "deno",
       "PYTHON_VERSION": "python", "RUST_VERSION": "rust", "RUBY_VERSION": "ruby", "PHP_VERSION": "php",
       "JAVA_VERSION": "openjdk", "JAVA_HOME": "openjdk", "DOTNET_VERSION": "dotnet", "ELIXIR_VERSION": "elixir"}

data = json.load(open(os.path.join(SRC, "data/simple-icons.json")))
data = data["icons"] if isinstance(data, dict) else data

def slug_of(icon):
    if icon.get("slug"):
        return icon["slug"]
    t = icon["title"].lower()
    for a, b in {"+": "plus", ".": "dot", "&": "and", "đ": "d", "ħ": "h", "ı": "i", "ĸ": "k", "ŀ": "l", "ł": "l", "ß": "ss", "ŧ": "t"}.items():
        t = t.replace(a, b)
    return "".join(c for c in t if c.isalnum())

hexes = {slug_of(i): i["hex"] for i in data}

# Simple Icons slug → names in the colour sets, where they differ. Square marks ("-icon") beat wordmarks.
COLOR_NAMES = {
    "nodedotjs": ["nodejs-icon", "nodejs"], "traefikproxy": ["traefik-proxy-icon", "traefikproxy"],
    "apachekafka": ["kafka-icon", "kafka", "apachekafka"], "apachecouchdb": ["couchdb", "apachecouchdb"],
    "apachecassandra": ["cassandra", "apachecassandra"], "apachemaven": ["maven", "apachemaven"],
    "openjdk": ["java", "openjdk"], "eclipseadoptium": ["java"], "dotnet": ["dotnet", "dotnetcore"],
    "deno": ["deno", "denojs"], "alpinelinux": ["alpinelinux"], "natsdotio": ["nats-icon", "nats"],
    "eclipsemosquitto": ["mosquitto"], "sonarqubeserver": ["sonarqube", "sonarqube-icon"],
    "envoyproxy": ["envoy-icon", "envoy"], "linux": ["linux-tux", "linux"], "r": ["r-lang", "r"],
}

def iconify(pkg):
    d = json.load(open(os.path.join(pkg, "icons.json")))
    return d

def iconify_svg(d, name):
    aliases = d.get("aliases", {})
    seen = 0
    while name in aliases and seen < 5:
        name, seen = aliases[name]["parent"], seen + 1
    icon = d["icons"].get(name)
    if not icon:
        return None
    w, h = icon.get("width", d.get("width", 16)), icon.get("height", d.get("height", 16))
    left, top = icon.get("left", 0), icon.get("top", 0)
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{left} {top} {w} {h}">{icon["body"]}</svg>'

COLOR_SETS = [("logos", iconify(LOGOS_PKG)), ("devicon", iconify(DEVICON_PKG))]
shutil.rmtree(OUT, ignore_errors=True)
os.makedirs(OUT)
used, color, source, missing = {}, set(), {}, []
for slug in sorted({s for s in list(IMAGES.values()) + list(ENV.values()) if s}):
    names = COLOR_NAMES.get(slug, []) + [slug + "-icon", slug]
    for set_name, d in COLOR_SETS:
        svg = next((x for x in (iconify_svg(d, n) for n in names) if x), None)
        if svg:
            open(os.path.join(OUT, slug + ".svg"), "w").write(svg)
            used[slug], source[slug] = hexes.get(slug, "808080"), set_name
            color.add(slug)
            break
    else:
        path = os.path.join(SRC, "icons", slug + ".svg")
        if os.path.exists(path) and slug in hexes:
            shutil.copy(path, os.path.join(OUT, slug + ".svg"))
            used[slug], source[slug] = hexes[slug], "simple-icons"
        else:
            missing.append(slug)
shutil.copy(os.path.join(SRC, "LICENSE.md"), os.path.join(OUT, "SIMPLE-ICONS-LICENSE.md"))
# The Iconify packages carry their license as metadata, so write it out with the attribution.
notice = []
for title, pkg in [("SVG Logos", LOGOS_PKG), ("Devicon", DEVICON_PKG)]:
    info = json.load(open(os.path.join(pkg, "info.json")))
    author, lic = info.get("author", {}), info.get("license", {})
    notice.append(f"{title} ({info.get('name', title)}), by {author.get('name', '?')} <{author.get('url', '')}>\n"
                  f"License: {lic.get('spdx', '?')} <{lic.get('url', '')}>\n")
mit = """Devicon is under the MIT License:

Copyright (c) 2015 konpa

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
"""
open(os.path.join(OUT, "LOGOS-LICENSE.txt"), "w").write("\n".join(notice) + "\nBrand names and logos belong to their owners.\n\n" + mit)

def lit(s):
    return f'Some("{s}")' if s in used else "None"

rs = ["// Generated by scripts/gen-logos.py from SVG Logos (CC0), Devicon (MIT) and Simple Icons (CC0).",
      "// Brand names and logos belong to their owners.",
      "", "/// (image name prefix, logo). Longest prefixes first, so `cp-kafka` wins over shorter names.",
      "pub const IMAGES: &[(&str, Option<&str>)] = &["]
for k in sorted(IMAGES, key=lambda k: (-len(k), k)):
    rs.append(f'    ("{k}", {lit(IMAGES[k])}),')
rs += ["];", "", "/// Environment variables official base images set, and the language they mean.",
       "pub const ENV: &[(&str, &str)] = &["]
rs += [f'    ("{k}", "{v}"),' for k, v in ENV.items() if v in used]
rs += ["];", "", "/// (logo, brand colour, full colour). One-colour logos are drawn on their brand colour.",
       "pub const COLORS: &[(&str, u32, bool)] = &["]
rs += [f'    ("{k}", 0x{v.lower()}, {str(k in color).lower()}),' for k, v in sorted(used.items())]
rs += ["];", "", "pub fn svg(slug: &str) -> Option<&'static [u8]> {", "    match slug {"]
rs += [f'        "{k}" => Some(include_bytes!("../assets/logos/{k}.svg")),' for k in sorted(used)]
rs += ["        _ => None,", "    }", "}", ""]
open(os.path.join(ROOT, "ui/src/logos.rs"), "w").write("\n".join(rs))
from collections import Counter
print(f"{len(used)} logos: {dict(Counter(source.values()))}; missing: {', '.join(missing) or 'none'}")
