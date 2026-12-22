#!/usr/bin/env python3
"""Sync Kovallent blog markdown to Dev.to and export Hashnode-ready copy.

Canonical URLs are always https://www.kovallent.com/blog/<slug>.html.
Dev.to sync is the automated path. Hashnode API sync runs only when
HASHNODE_TOKEN is set; otherwise use --export-hashnode for a paste-ready copy.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Iterable, Mapping, MutableMapping, Sequence

CANONICAL_HOST = "www.kovallent.com"
CANONICAL_PREFIX = f"https://{CANONICAL_HOST}/blog/"
HASHNODE_HOST = "kovallent.hashnode.dev"
HASHNODE_GRAPHQL_URL = "https://gql.hashnode.com"
HASHNODE_GRAPHQL_FALLBACK_URL = "https://gql-beta.hashnode.com"
DEVTO_API_BASE = "https://dev.to/api"
DEVTO_USERNAME = "kovallent"
USER_AGENT = "kovallent-blog-crosspost/1.0"

HttpFn = Callable[[str, str, Mapping[str, str] | None, bytes | None], "HttpResponse"]


@dataclass
class HttpResponse:
    status: int
    headers: Mapping[str, str]
    body: bytes

    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def json(self) -> Any:
        if not self.body:
            return None
        return json.loads(self.text())


@dataclass
class BlogPost:
    path: Path
    slug: str
    title: str
    subtitle: str
    description: str
    tags: list[str]
    markdown: str
    draft: bool = False
    crosspost: bool = True
    date: str = ""
    updated: str = ""

    @property
    def canonical_url(self) -> str:
        return canonical_url_for_slug(self.slug)

    @property
    def skip_reason(self) -> str | None:
        if self.draft:
            return "draft: true"
        if not self.crosspost:
            return "crosspost: false"
        return None


@dataclass
class PlatformResult:
    platform: str
    action: str
    remote_id: str | None = None
    url: str | None = None
    detail: str = ""


@dataclass
class SyncReport:
    results: list[PlatformResult] = field(default_factory=list)
    skipped: list[str] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)
    missing_secrets: list[str] = field(default_factory=list)


def canonical_url_for_slug(slug: str) -> str:
    cleaned = slug.strip().strip("/")
    if cleaned.endswith(".html"):
        cleaned = cleaned[: -len(".html")]
    if cleaned.endswith(".md"):
        cleaned = cleaned[: -len(".md")]
    if not cleaned or "/" in cleaned or cleaned in {".", ".."}:
        raise ValueError(f"invalid blog slug: {slug!r}")
    return f"{CANONICAL_PREFIX}{cleaned}.html"


def normalize_canonical_url(url: str | None) -> str:
    if not url:
        return ""
    parsed = urllib.parse.urlparse(url.strip())
    host = (parsed.hostname or "").lower()
    if host.startswith("www."):
        host = host[4:]
    path = parsed.path or ""
    if path.endswith("/"):
        path = path[:-1]
    if path and not path.endswith(".html") and path.startswith("/blog/"):
        path = f"{path}.html"
    return f"https://{host}{path}".lower()


def canonical_urls_match(left: str | None, right: str | None) -> bool:
    return bool(left and right and normalize_canonical_url(left) == normalize_canonical_url(right))


def slug_from_canonical_url(url: str | None) -> str | None:
    normalized = normalize_canonical_url(url)
    match = re.search(r"/blog/([^/]+)\.html$", normalized)
    return match.group(1) if match else None


def normalize_devto_tag(tag: str) -> str:
    return re.sub(r"[^a-z0-9]", "", tag.strip().lower())


def normalize_devto_tags(tags: Sequence[str], limit: int = 4) -> list[str]:
    seen: list[str] = []
    for tag in tags:
        cleaned = normalize_devto_tag(tag)
        if cleaned and cleaned not in seen:
            seen.append(cleaned)
        if len(seen) >= limit:
            break
    return seen


def _yaml_quote(value: str) -> str:
    if value == "" or any(ch in value for ch in ":#{}[],&*?|>!%@`'\"\n"):
        escaped = value.replace("\\", "\\\\").replace('"', '\\"')
        return f'"{escaped}"'
    return value


def render_hashnode_export(post: BlogPost) -> str:
    """Return paste-ready Hashnode markdown with frontmatter and canonical URL."""
    tags = [tag["slug"] for tag in hashnode_tags(post.tags)]
    lines = [
        "---",
        f"title: {_yaml_quote(post.title)}",
        f"subtitle: {_yaml_quote(post.subtitle or post.description)}",
        f"slug: {post.slug}",
        f"canonical: {post.canonical_url}",
        f"originalArticleURL: {post.canonical_url}",
    ]
    if tags:
        lines.append("tags:")
        lines.extend(f"  - {tag}" for tag in tags)
    lines.extend(["---", "", post.markdown.rstrip(), ""])
    return "\n".join(lines)


def export_hashnode_posts(
    posts: Sequence[BlogPost],
    export_dir: Path | None = None,
) -> list[tuple[BlogPost, str]]:
    rendered: list[tuple[BlogPost, str]] = []
    if export_dir:
        export_dir.mkdir(parents=True, exist_ok=True)
    for post in posts:
        if post.skip_reason:
            continue
        text = render_hashnode_export(post)
        rendered.append((post, text))
        if export_dir:
            (export_dir / f"{post.slug}.md").write_text(text, encoding="utf-8")
    return rendered


def hashnode_tags(tags: Sequence[str]) -> list[dict[str, str]]:
    out: list[dict[str, str]] = []
    seen: set[str] = set()
    for tag in tags:
        slug = re.sub(r"[^a-z0-9-]", "", tag.strip().lower().replace(" ", "-"))
        slug = re.sub(r"-{2,}", "-", slug).strip("-")
        if not slug or slug in seen:
            continue
        seen.add(slug)
        out.append({"slug": slug, "name": tag.strip() or slug})
        if len(out) >= 5:
            break
    return out


def _parse_scalar(raw: str) -> Any:
    value = raw.strip()
    if not value:
        return ""
    if (value.startswith('"') and value.endswith('"')) or (
        value.startswith("'") and value.endswith("'")
    ):
        return value[1:-1]
    lowered = value.lower()
    if lowered in {"true", "yes", "on"}:
        return True
    if lowered in {"false", "no", "off"}:
        return False
    if value.startswith("[") and value.endswith("]"):
        inner = value[1:-1].strip()
        if not inner:
            return []
        return [_parse_scalar(part) for part in inner.split(",")]
    return value


def parse_frontmatter(text: str) -> tuple[dict[str, Any], str]:
    if not text.startswith("---"):
        return {}, text
    lines = text.splitlines()
    if not lines or lines[0].strip() != "---":
        return {}, text
    end = None
    for index, line in enumerate(lines[1:], start=1):
        if line.strip() == "---":
            end = index
            break
    if end is None:
        raise ValueError("frontmatter starts with --- but is not closed")
    meta: dict[str, Any] = {}
    current_list: str | None = None
    for raw_line in lines[1:end]:
        if not raw_line.strip() or raw_line.strip().startswith("#"):
            continue
        list_item = re.match(r"^\s*-\s+(.*)$", raw_line)
        if list_item and current_list:
            meta.setdefault(current_list, [])
            if not isinstance(meta[current_list], list):
                raise ValueError(f"frontmatter key {current_list} is not a list")
            meta[current_list].append(_parse_scalar(list_item.group(1)))
            continue
        current_list = None
        if ":" not in raw_line:
            raise ValueError(f"invalid frontmatter line: {raw_line}")
        key, rest = raw_line.split(":", 1)
        key = key.strip()
        rest = rest.strip()
        if rest == "":
            meta[key] = []
            current_list = key
        else:
            meta[key] = _parse_scalar(rest)
    body = "\n".join(lines[end + 1 :])
    if text.endswith("\n") and not body.endswith("\n"):
        body += "\n"
    return meta, body.lstrip("\n")


def _as_bool(value: Any, default: bool) -> bool:
    if value is None or value == "":
        return default
    if isinstance(value, bool):
        return value
    if isinstance(value, str):
        return _parse_scalar(value) is True
    return bool(value)


def _as_tags(value: Any) -> list[str]:
    if value is None or value == "":
        return []
    if isinstance(value, list):
        return [str(item).strip() for item in value if str(item).strip()]
    if isinstance(value, str):
        if value.startswith("[") and value.endswith("]"):
            parsed = _parse_scalar(value)
            if isinstance(parsed, list):
                return [str(item).strip() for item in parsed if str(item).strip()]
        return [part.strip() for part in value.split(",") if part.strip()]
    return [str(value)]


def load_post(path: Path) -> BlogPost:
    text = path.read_text(encoding="utf-8")
    meta, body = parse_frontmatter(text)
    slug = str(meta.get("slug") or path.stem).strip()
    title = str(meta.get("title") or "").strip()
    if not title:
        raise ValueError(f"{path}: missing title in frontmatter")
    subtitle = str(meta.get("subtitle") or meta.get("description") or "").strip()
    description = str(meta.get("description") or subtitle).strip()
    return BlogPost(
        path=path,
        slug=slug,
        title=title,
        subtitle=subtitle,
        description=description,
        tags=_as_tags(meta.get("tags")),
        markdown=body.strip() + "\n",
        draft=_as_bool(meta.get("draft"), False),
        crosspost=_as_bool(meta.get("crosspost"), True),
        date=str(meta.get("date") or ""),
        updated=str(meta.get("updated") or ""),
    )


def discover_posts(posts_dir: Path) -> list[BlogPost]:
    posts = [load_post(path) for path in sorted(posts_dir.glob("*.md"))]
    slugs = [post.slug for post in posts]
    duplicates = sorted({slug for slug in slugs if slugs.count(slug) > 1})
    if duplicates:
        raise ValueError(f"duplicate blog slugs: {', '.join(duplicates)}")
    return posts


def load_manifest(path: Path) -> dict[str, Any]:
    if not path.exists():
        return {"posts": {}}
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError(f"{path}: manifest must be a JSON object")
    data.setdefault("posts", {})
    return data


def save_manifest(path: Path, manifest: Mapping[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def default_http(
    method: str,
    url: str,
    headers: Mapping[str, str] | None = None,
    body: bytes | None = None,
) -> HttpResponse:
    request_headers = {"User-Agent": USER_AGENT, "Accept": "application/json"}
    if headers:
        request_headers.update(headers)
    request = urllib.request.Request(url, data=body, headers=request_headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return HttpResponse(
                status=getattr(response, "status", 200),
                headers={k.lower(): v for k, v in response.headers.items()},
                body=response.read(),
            )
    except urllib.error.HTTPError as error:
        return HttpResponse(
            status=error.code,
            headers={k.lower(): v for k, v in error.headers.items()} if error.headers else {},
            body=error.read() if error.fp else b"",
        )


class HttpClient:
    def __init__(self, http: HttpFn | None = None) -> None:
        self.http = http or default_http

    def request(
        self,
        method: str,
        url: str,
        headers: Mapping[str, str] | None = None,
        payload: Any = None,
    ) -> HttpResponse:
        body = None
        request_headers = dict(headers or {})
        if payload is not None:
            body = json.dumps(payload).encode("utf-8")
            request_headers.setdefault("Content-Type", "application/json")
        return self.http(method, url, request_headers, body)


def _hashnode_headers(token: str) -> dict[str, str]:
    value = token.strip()
    if value.lower().startswith("bearer "):
        return {"Authorization": value}
    return {"Authorization": value}


def resolve_hashnode_endpoint(client: HttpClient, preferred: str | None = None) -> str:
    candidates = []
    if preferred:
        candidates.append(preferred.rstrip("/"))
    candidates.extend([HASHNODE_GRAPHQL_URL, HASHNODE_GRAPHQL_FALLBACK_URL])
    seen: set[str] = set()
    last_error = "no Hashnode GraphQL endpoint responded"
    for endpoint in candidates:
        if endpoint in seen:
            continue
        seen.add(endpoint)
        response = client.request(
            "POST",
            endpoint,
            payload={"query": "query { __typename }"},
        )
        content_type = (response.headers.get("content-type") or "").lower()
        location = response.headers.get("location") or ""
        if response.status in {301, 302, 307, 308}:
            if "gql-beta.hashnode.com" in location:
                return HASHNODE_GRAPHQL_FALLBACK_URL
            last_error = f"{endpoint} redirected to {location or 'an unknown location'}"
            continue
        if response.status == 200 and "json" in content_type:
            return endpoint
        if response.status == 200 and response.text().lstrip().startswith("{"):
            return endpoint
        last_error = f"{endpoint} returned HTTP {response.status}"
    raise RuntimeError(
        "Hashnode GraphQL API is unavailable at "
        f"{HASHNODE_GRAPHQL_URL}. {last_error}. "
        f"Current Hashnode GraphQL endpoint: {HASHNODE_GRAPHQL_FALLBACK_URL}."
    )


def hashnode_graphql(
    client: HttpClient,
    endpoint: str,
    token: str | None,
    query: str,
    variables: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    headers = _hashnode_headers(token) if token else {}
    response = client.request(
        "POST",
        endpoint,
        headers=headers,
        payload={"query": query, "variables": dict(variables or {})},
    )
    if response.status >= 400:
        raise RuntimeError(f"Hashnode HTTP {response.status}: {response.text()[:500]}")
    try:
        payload = response.json()
    except json.JSONDecodeError as error:
        raise RuntimeError(
            f"Hashnode returned non-JSON from {endpoint}: {response.text()[:300]}"
        ) from error
    if not isinstance(payload, dict):
        raise RuntimeError("Hashnode returned an unexpected payload")
    errors = payload.get("errors") or []
    if errors:
        messages = "; ".join(str(item.get("message") or item) for item in errors)
        raise RuntimeError(f"Hashnode GraphQL error: {messages}")
    data = payload.get("data")
    if not isinstance(data, dict):
        raise RuntimeError("Hashnode GraphQL response missing data")
    return data


PUBLICATION_ID_QUERY = """
query PublicationId($host: String!) {
  publication(host: $host) { id title }
}
"""

PUBLICATION_POST_QUERY = """
query PublicationPost($host: String!, $slug: String!) {
  publication(host: $host) {
    id
    post(slug: $slug) { id slug title canonicalUrl url }
  }
}
"""

PUBLICATION_POSTS_QUERY = """
query PublicationPosts($host: String!, $first: Int!) {
  publication(host: $host) {
    id
    posts(first: $first) {
      edges { node { id slug title canonicalUrl url } }
    }
  }
}
"""

PUBLISH_POST_MUTATION = """
mutation PublishPost($input: PublishPostInput!) {
  publishPost(input: $input) {
    post { id slug url canonicalUrl }
  }
}
"""

UPDATE_POST_MUTATION = """
mutation UpdatePost($input: UpdatePostInput!) {
  updatePost(input: $input) {
    post { id slug url canonicalUrl }
  }
}
"""


def resolve_hashnode_publication_id(
    client: HttpClient,
    endpoint: str,
    token: str | None,
    publication_id: str | None,
    host: str = HASHNODE_HOST,
) -> str:
    if publication_id:
        return publication_id
    data = hashnode_graphql(client, endpoint, token, PUBLICATION_ID_QUERY, {"host": host})
    publication = data.get("publication") or {}
    resolved = publication.get("id")
    if not resolved:
        raise RuntimeError(f"could not resolve Hashnode publication for host {host}")
    return str(resolved)


def lookup_hashnode_post(
    client: HttpClient,
    endpoint: str,
    token: str | None,
    post: BlogPost,
    host: str = HASHNODE_HOST,
    manifest_entry: Mapping[str, Any] | None = None,
) -> dict[str, Any] | None:
    data = hashnode_graphql(
        client,
        endpoint,
        token,
        PUBLICATION_POST_QUERY,
        {"host": host, "slug": post.slug},
    )
    publication = data.get("publication") or {}
    found = publication.get("post")
    if found and found.get("id"):
        return found

    listed = hashnode_graphql(
        client,
        endpoint,
        token,
        PUBLICATION_POSTS_QUERY,
        {"host": host, "first": 50},
    )
    edges = (((listed.get("publication") or {}).get("posts") or {}).get("edges")) or []
    for edge in edges:
        node = (edge or {}).get("node") or {}
        if node.get("slug") == post.slug or canonical_urls_match(
            node.get("canonicalUrl"), post.canonical_url
        ):
            return node

    manifest_id = (manifest_entry or {}).get("hashnode_id")
    if manifest_id:
        return {"id": manifest_id, "slug": post.slug}
    return None


def hashnode_input(post: BlogPost, publication_id: str | None = None) -> dict[str, Any]:
    payload: dict[str, Any] = {
        "title": post.title,
        "subtitle": post.subtitle,
        "slug": post.slug,
        "contentMarkdown": post.markdown,
        "originalArticleURL": post.canonical_url,
        "tags": hashnode_tags(post.tags),
    }
    if publication_id:
        payload["publicationId"] = publication_id
    return payload


def sync_hashnode_post(
    client: HttpClient,
    post: BlogPost,
    *,
    token: str,
    publication_id: str | None,
    endpoint: str,
    dry_run: bool,
    manifest_entry: Mapping[str, Any] | None = None,
) -> PlatformResult:
    existing = lookup_hashnode_post(
        client, endpoint, token, post, manifest_entry=manifest_entry
    )
    if existing and existing.get("id"):
        action = "update"
        remote_id = str(existing["id"])
        if dry_run:
            return PlatformResult("hashnode", "dry-run-update", remote_id, existing.get("url"))
        data = hashnode_graphql(
            client,
            endpoint,
            token,
            UPDATE_POST_MUTATION,
            {"input": {"id": remote_id, **hashnode_input(post)}},
        )
        updated = ((data.get("updatePost") or {}).get("post")) or {}
        return PlatformResult(
            "hashnode",
            action,
            str(updated.get("id") or remote_id),
            updated.get("url") or existing.get("url"),
        )

    resolved_publication = resolve_hashnode_publication_id(
        client, endpoint, token, publication_id
    )
    if dry_run:
        return PlatformResult("hashnode", "dry-run-create")
    data = hashnode_graphql(
        client,
        endpoint,
        token,
        PUBLISH_POST_MUTATION,
        {"input": hashnode_input(post, resolved_publication)},
    )
    created = ((data.get("publishPost") or {}).get("post")) or {}
    if not created.get("id"):
        raise RuntimeError("Hashnode publishPost did not return a post id")
    return PlatformResult("hashnode", "create", str(created["id"]), created.get("url"))


def _devto_headers(api_key: str | None) -> dict[str, str]:
    headers = {"Accept": "application/vnd.forem.api-v1+json"}
    if api_key:
        headers["api-key"] = api_key
    return headers


def list_devto_articles(client: HttpClient, api_key: str | None) -> list[dict[str, Any]]:
    articles: list[dict[str, Any]] = []
    page = 1
    while page <= 10:
        if api_key:
            url = f"{DEVTO_API_BASE}/articles/me/all?per_page=100&page={page}"
        else:
            url = (
                f"{DEVTO_API_BASE}/articles?username={DEVTO_USERNAME}"
                f"&per_page=100&page={page}"
            )
        response = client.request("GET", url, headers=_devto_headers(api_key))
        if response.status >= 400:
            raise RuntimeError(f"Dev.to list HTTP {response.status}: {response.text()[:400]}")
        batch = response.json() or []
        if not isinstance(batch, list) or not batch:
            break
        articles.extend(item for item in batch if isinstance(item, dict))
        if len(batch) < 100:
            break
        page += 1
    return articles


def lookup_devto_article(
    client: HttpClient,
    post: BlogPost,
    api_key: str | None,
    manifest_entry: Mapping[str, Any] | None = None,
) -> dict[str, Any] | None:
    manifest_id = (manifest_entry or {}).get("devto_id")
    if manifest_id:
        response = client.request(
            "GET",
            f"{DEVTO_API_BASE}/articles/{manifest_id}",
            headers=_devto_headers(api_key),
        )
        if response.status == 200:
            payload = response.json()
            if isinstance(payload, dict) and payload.get("id"):
                return payload

    for article in list_devto_articles(client, api_key):
        if canonical_urls_match(article.get("canonical_url"), post.canonical_url):
            return article
        if article.get("slug") == post.slug:
            return article
        if slug_from_canonical_url(article.get("canonical_url")) == post.slug:
            return article
    return None


def devto_article_payload(post: BlogPost) -> dict[str, Any]:
    return {
        "article": {
            "title": post.title,
            "body_markdown": post.markdown,
            "published": True,
            "canonical_url": post.canonical_url,
            "description": post.description,
            "tags": normalize_devto_tags(post.tags),
        }
    }


def sync_devto_post(
    client: HttpClient,
    post: BlogPost,
    *,
    api_key: str,
    dry_run: bool,
    manifest_entry: Mapping[str, Any] | None = None,
) -> PlatformResult:
    existing = lookup_devto_article(client, post, api_key, manifest_entry)
    payload = devto_article_payload(post)
    if existing and existing.get("id"):
        remote_id = str(existing["id"])
        if dry_run:
            return PlatformResult(
                "devto", "dry-run-update", remote_id, existing.get("url")
            )
        response = client.request(
            "PUT",
            f"{DEVTO_API_BASE}/articles/{remote_id}",
            headers=_devto_headers(api_key),
            payload=payload,
        )
        if response.status >= 400:
            raise RuntimeError(f"Dev.to update HTTP {response.status}: {response.text()[:400]}")
        updated = response.json() or {}
        return PlatformResult(
            "devto",
            "update",
            str(updated.get("id") or remote_id),
            updated.get("url") or existing.get("url"),
        )

    if dry_run:
        return PlatformResult("devto", "dry-run-create")
    response = client.request(
        "POST",
        f"{DEVTO_API_BASE}/articles",
        headers=_devto_headers(api_key),
        payload=payload,
    )
    if response.status >= 400:
        raise RuntimeError(f"Dev.to create HTTP {response.status}: {response.text()[:400]}")
    created = response.json() or {}
    if not created.get("id"):
        raise RuntimeError("Dev.to create did not return an article id")
    return PlatformResult("devto", "create", str(created["id"]), created.get("url"))


def select_posts(
    posts: Sequence[BlogPost],
    slug: str | None = None,
    changed_files: Sequence[str] | None = None,
) -> list[BlogPost]:
    selected = list(posts)
    if slug:
        selected = [post for post in selected if post.slug == slug]
        if not selected:
            raise ValueError(f"no blog post with slug {slug}")
    if changed_files:
        changed = {Path(path).as_posix() for path in changed_files}
        post_changes = [
            post
            for post in selected
            if post.path.as_posix() in changed
            or post.path.name in {Path(path).name for path in changed}
        ]
        tooling_changed = any(
            path.startswith("tools/blog_crosspost/")
            or path.startswith(".github/workflows/sync-blog-crossposts.yml")
            or path == "blog/crosspost-manifest.json"
            for path in changed
        )
        if post_changes:
            selected = post_changes
        elif tooling_changed:
            selected = list(selected)
        else:
            selected = []
    return selected


MISSING_SECRET_HELP = """\
Dev.to sync is not configured yet. Add this GitHub Actions secret:
  DEVTO_API_KEY               Dev.to API key (required for automated sync)
Optional Hashnode secrets, only if you want API sync instead of copy-paste:
  HASHNODE_TOKEN              Hashnode personal access token
  HASHNODE_PUBLICATION_ID     optional; otherwise resolved from kovallent.hashnode.dev
Until DEVTO_API_KEY is added, merges skip live sync. Export Hashnode markdown with:
  python3 tools/blog_crosspost/sync.py --export-hashnode
See docs/blog-crosspost.md.
"""


def sync_posts(
    posts: Sequence[BlogPost],
    *,
    manifest: MutableMapping[str, Any],
    hashnode_token: str | None,
    hashnode_publication_id: str | None,
    devto_api_key: str | None,
    dry_run: bool = False,
    http: HttpFn | None = None,
    hashnode_endpoint: str | None = None,
) -> SyncReport:
    report = SyncReport()
    client = HttpClient(http)
    manifest_posts = manifest.setdefault("posts", {})

    if not devto_api_key:
        report.missing_secrets.append("DEVTO_API_KEY")

    endpoint = None
    if hashnode_token:
        try:
            endpoint = hashnode_endpoint or resolve_hashnode_endpoint(client)
        except Exception as error:  # noqa: BLE001 - surfaced in the report
            if not dry_run:
                report.errors.append(str(error))
            else:
                endpoint = hashnode_endpoint or HASHNODE_GRAPHQL_FALLBACK_URL

    for post in posts:
        reason = post.skip_reason
        if reason:
            report.skipped.append(f"{post.slug}: skipped ({reason})")
            continue
        entry = manifest_posts.setdefault(post.slug, {})
        entry["canonical_url"] = post.canonical_url

        if hashnode_token:
            if endpoint:
                try:
                    result = sync_hashnode_post(
                        client,
                        post,
                        token=hashnode_token,
                        publication_id=hashnode_publication_id,
                        endpoint=endpoint,
                        dry_run=dry_run,
                        manifest_entry=entry,
                    )
                    report.results.append(result)
                    if result.remote_id:
                        entry["hashnode_id"] = result.remote_id
                    if result.url:
                        entry["hashnode_url"] = result.url
                except Exception as error:  # noqa: BLE001
                    report.errors.append(f"{post.slug} hashnode: {error}")
        else:
            report.results.append(
                PlatformResult(
                    "hashnode",
                    "export-only",
                    detail="HASHNODE_TOKEN is not set; use --export-hashnode",
                )
            )

        if devto_api_key or dry_run:
            try:
                result = sync_devto_post(
                    client,
                    post,
                    api_key=devto_api_key or "",
                    dry_run=dry_run,
                    manifest_entry=entry,
                )
                report.results.append(result)
                if result.remote_id:
                    entry["devto_id"] = (
                        int(result.remote_id)
                        if str(result.remote_id).isdigit()
                        else result.remote_id
                    )
                if result.url:
                    entry["devto_url"] = result.url
            except Exception as error:  # noqa: BLE001
                report.errors.append(f"{post.slug} devto: {error}")

    return report


def format_report(report: SyncReport, dry_run: bool) -> str:
    lines = ["Blog cross-post sync" + (" (dry run)" if dry_run else "")]
    if report.missing_secrets:
        lines.append("Missing secrets: " + ", ".join(report.missing_secrets))
        lines.append(MISSING_SECRET_HELP.rstrip())
    else:
        lines.append("Hashnode API sync is optional and stays off unless HASHNODE_TOKEN is set.")
    for item in report.skipped:
        lines.append(item)
    for result in report.results:
        bits = [result.platform, result.action]
        if result.remote_id:
            bits.append(f"id={result.remote_id}")
        if result.url:
            bits.append(result.url)
        if result.detail:
            bits.append(result.detail)
        lines.append(" ".join(bits))
    for error in report.errors:
        lines.append(f"ERROR {error}")
    return "\n".join(lines) + "\n"


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--posts-dir", default="blog/posts")
    parser.add_argument("--manifest", default="blog/crosspost-manifest.json")
    parser.add_argument("--slug", default="")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--changed-file", action="append", default=[])
    parser.add_argument("--write-manifest", action="store_true")
    parser.add_argument(
        "--export-hashnode",
        action="store_true",
        help="Print paste-ready Hashnode markdown with canonical URL frontmatter",
    )
    parser.add_argument(
        "--export-dir",
        default="",
        help="Directory for Hashnode export files (used with --export-hashnode)",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None, http: HttpFn | None = None) -> int:
    args = parse_args(argv)
    posts_dir = Path(args.posts_dir)
    manifest_path = Path(args.manifest)
    posts = discover_posts(posts_dir)
    selected = select_posts(posts, slug=args.slug or None, changed_files=args.changed_file or None)
    manifest = load_manifest(manifest_path)
    dry_run = bool(args.dry_run)
    hashnode_token = os.environ.get("HASHNODE_TOKEN") or None
    devto_api_key = os.environ.get("DEVTO_API_KEY") or None
    publication_id = os.environ.get("HASHNODE_PUBLICATION_ID") or None

    if not selected:
        print("No blog posts selected for cross-post sync.")
        return 0

    if args.export_hashnode:
        export_dir = Path(args.export_dir) if args.export_dir else None
        rendered = export_hashnode_posts(selected, export_dir)
        if not rendered:
            print("No eligible posts to export for Hashnode.")
            return 0
        for index, (post, text) in enumerate(rendered):
            if index:
                sys.stdout.write("\n")
            sys.stdout.write(f"===== Hashnode export: {post.slug} =====\n")
            sys.stdout.write(f"Canonical URL: {post.canonical_url}\n")
            sys.stdout.write(
                "Paste the markdown below into Hashnode and set the canonical URL "
                f"to {post.canonical_url}\n\n"
            )
            sys.stdout.write(text)
        if export_dir:
            print(f"Wrote {len(rendered)} Hashnode export file(s) to {export_dir}")
        return 0

    if not dry_run and not devto_api_key:
        print(MISSING_SECRET_HELP)
        print("Skipping live Dev.to sync so this merge does not fail before the secret is added.")
        rendered = export_hashnode_posts(selected)
        if rendered:
            print(
                f"Hashnode copy-paste export is available for {len(rendered)} post(s). "
                "Run with --export-hashnode."
            )
        return 0

    report = sync_posts(
        selected,
        manifest=manifest,
        hashnode_token=hashnode_token,
        hashnode_publication_id=publication_id,
        devto_api_key=devto_api_key,
        dry_run=dry_run,
        http=http,
    )
    sys.stdout.write(format_report(report, dry_run))
    if args.write_manifest and not dry_run:
        save_manifest(manifest_path, manifest)
    if report.errors:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
