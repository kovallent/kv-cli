#!/usr/bin/env python3
"""Unit tests for the blog Dev.to sync and Hashnode export helper."""

from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools" / "blog_crosspost"))

import sync  # noqa: E402


FIXTURE = ROOT / "tests" / "fixtures" / "blog_crosspost" / "sample-post.md"
LIVE_SLUG = "claude-code-cursor-post-edit-hooks-data-pipelines"
LIVE_CANONICAL = f"https://www.kovallent.com/blog/{LIVE_SLUG}.html"
LIVE_DEVTO_ID = 5332386


class FakeHttp:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, dict, bytes | None]] = []
        self.routes: dict[tuple[str, str], sync.HttpResponse] = {}

    def add(self, method: str, url: str, status: int, payload) -> None:
        body = payload if isinstance(payload, (bytes, bytearray)) else json.dumps(payload).encode()
        self.routes[(method.upper(), url)] = sync.HttpResponse(
            status=status,
            headers={"content-type": "application/json"},
            body=body,
        )

    def __call__(self, method, url, headers, body):
        self.calls.append((method.upper(), url, dict(headers or {}), body))
        key = (method.upper(), url)
        if key in self.routes:
            return self.routes[key]
        # Prefix match for query-string URLs registered without every page.
        for (route_method, route_url), response in self.routes.items():
            if route_method == method.upper() and url.startswith(route_url):
                return response
        return sync.HttpResponse(404, {"content-type": "application/json"}, b'{"error":"not found"}')

    def methods(self) -> list[str]:
        return [method for method, _, _, _ in self.calls]


def load_fixture_post() -> sync.BlogPost:
    return sync.load_post(FIXTURE)


class CanonicalUrlTests(unittest.TestCase):
    def test_canonical_url_always_uses_www_and_html(self):
        self.assertEqual(
            sync.canonical_url_for_slug(LIVE_SLUG),
            LIVE_CANONICAL,
        )
        self.assertEqual(
            sync.canonical_url_for_slug(f"{LIVE_SLUG}.html"),
            LIVE_CANONICAL,
        )
        self.assertTrue(sync.canonical_url_for_slug("sample-pipeline-hooks").startswith("https://www."))
        self.assertTrue(sync.canonical_url_for_slug("sample-pipeline-hooks").endswith(".html"))

    def test_existing_non_www_canonical_still_matches(self):
        self.assertTrue(
            sync.canonical_urls_match(
                "https://kovallent.com/blog/claude-code-cursor-post-edit-hooks-data-pipelines.html",
                LIVE_CANONICAL,
            )
        )
        self.assertTrue(
            sync.canonical_urls_match(
                "https://www.kovallent.com/blog/claude-code-cursor-post-edit-hooks-data-pipelines",
                LIVE_CANONICAL,
            )
        )


class FrontmatterTests(unittest.TestCase):
    def test_extracts_frontmatter_and_markdown_body(self):
        post = load_fixture_post()
        self.assertEqual(post.slug, "sample-pipeline-hooks")
        self.assertEqual(post.title, "Sample pipeline hooks post")
        self.assertEqual(post.subtitle, "A short subtitle for the sample post.")
        self.assertEqual(post.tags, ["Python", "Data Engineering", "AI", "Cursor", "Claude Code"])
        self.assertIn("Body paragraph with `code`.", post.markdown)
        self.assertNotIn("title:", post.markdown)
        self.assertFalse(post.draft)
        self.assertTrue(post.crosspost)

    def test_inline_tag_list_and_opt_out_flags(self):
        text = """---
title: Draft post
tags: [python, data-engineering]
draft: true
crosspost: false
---

Hidden body.
"""
        meta, body = sync.parse_frontmatter(text)
        self.assertEqual(meta["tags"], ["python", "data-engineering"])
        self.assertTrue(meta["draft"])
        self.assertFalse(meta["crosspost"])
        self.assertEqual(body.strip(), "Hidden body.")


class TagNormalizationTests(unittest.TestCase):
    def test_devto_tags_are_lowercase_alphanumeric_and_capped_at_four(self):
        tags = sync.normalize_devto_tags(
            ["Python", "Data Engineering", "AI", "Cursor", "Claude Code"]
        )
        self.assertEqual(tags, ["python", "dataengineering", "ai", "cursor"])
        self.assertTrue(all(tag.isalnum() and tag == tag.lower() for tag in tags))
        self.assertLessEqual(len(tags), 4)


class HashnodeExportTests(unittest.TestCase):
    def test_export_includes_canonical_url_and_body(self):
        post = sync.load_post(ROOT / "blog" / "posts" / f"{LIVE_SLUG}.md")
        exported = sync.render_hashnode_export(post)
        self.assertIn(f"canonical: {LIVE_CANONICAL}", exported)
        self.assertIn(f"originalArticleURL: {LIVE_CANONICAL}", exported)
        self.assertIn(f"slug: {LIVE_SLUG}", exported)
        self.assertIn("When a coding agent edits a Python ETL job", exported)
        self.assertTrue(exported.startswith("---\n"))

    def test_export_command_writes_ready_to_paste_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            export_dir = Path(tmp) / "hashnode"
            stdout = io.StringIO()
            with mock.patch("sys.stdout", stdout):
                code = sync.main(
                    [
                        "--posts-dir",
                        str(ROOT / "blog" / "posts"),
                        "--slug",
                        LIVE_SLUG,
                        "--export-hashnode",
                        "--export-dir",
                        str(export_dir),
                    ]
                )
            self.assertEqual(code, 0)
            written = (export_dir / f"{LIVE_SLUG}.md").read_text(encoding="utf-8")
            self.assertIn(LIVE_CANONICAL, written)
            self.assertIn("Canonical URL: " + LIVE_CANONICAL, stdout.getvalue())


class DevtoSyncTests(unittest.TestCase):
    def setUp(self):
        self.post = load_fixture_post()
        self.http = FakeHttp()

    def test_creates_when_no_existing_article(self):
        self.http.add("GET", "https://dev.to/api/articles/me/all?per_page=100&page=1", 200, [])
        self.http.add(
            "POST",
            "https://dev.to/api/articles",
            201,
            {"id": 99, "url": "https://dev.to/kovallent/sample-pipeline-hooks"},
        )
        result = sync.sync_devto_post(
            sync.HttpClient(self.http),
            self.post,
            api_key="test-key",
            dry_run=False,
        )
        self.assertEqual(result.action, "create")
        self.assertEqual(result.remote_id, "99")
        post_calls = [call for call in self.http.calls if call[0] == "POST"]
        self.assertEqual(len(post_calls), 1)
        payload = json.loads(post_calls[0][3].decode())
        article = payload["article"]
        self.assertEqual(
            article["canonical_url"],
            "https://www.kovallent.com/blog/sample-pipeline-hooks.html",
        )
        self.assertEqual(article["tags"], ["python", "dataengineering", "ai", "cursor"])
        self.assertTrue(article["published"])
        self.assertEqual(article["title"], self.post.title)
        self.assertEqual(article["description"], self.post.description)
        self.assertIn("Body paragraph", article["body_markdown"])
        self.assertEqual(post_calls[0][2].get("api-key"), "test-key")

    def test_updates_existing_article_matched_by_canonical_url(self):
        self.http.add(
            "GET",
            "https://dev.to/api/articles/me/all?per_page=100&page=1",
            200,
            [
                {
                    "id": LIVE_DEVTO_ID,
                    "slug": "wiring-claude-code-and-cursor-hooks-to-catch-pipeline-environment-bugs-before-git-commit-476l",
                    "canonical_url": "https://kovallent.com/blog/claude-code-cursor-post-edit-hooks-data-pipelines.html",
                    "url": "https://dev.to/kovallent/wiring-claude-code-and-cursor-hooks-to-catch-pipeline-environment-bugs-before-git-commit-476l",
                }
            ],
        )
        live_post = sync.load_post(ROOT / "blog" / "posts" / f"{LIVE_SLUG}.md")
        self.http.add(
            "PUT",
            f"https://dev.to/api/articles/{LIVE_DEVTO_ID}",
            200,
            {"id": LIVE_DEVTO_ID, "url": "https://dev.to/kovallent/existing"},
        )
        result = sync.sync_devto_post(
            sync.HttpClient(self.http),
            live_post,
            api_key="test-key",
            dry_run=False,
        )
        self.assertEqual(result.action, "update")
        self.assertEqual(result.remote_id, str(LIVE_DEVTO_ID))
        self.assertNotIn("POST", self.http.methods())
        put_calls = [call for call in self.http.calls if call[0] == "PUT"]
        self.assertEqual(len(put_calls), 1)
        payload = json.loads(put_calls[0][3].decode())
        self.assertEqual(payload["article"]["canonical_url"], LIVE_CANONICAL)

    def test_manifest_id_resolves_live_post_to_update(self):
        live_post = sync.load_post(ROOT / "blog" / "posts" / f"{LIVE_SLUG}.md")
        self.http.add(
            "GET",
            f"https://dev.to/api/articles/{LIVE_DEVTO_ID}",
            200,
            {
                "id": LIVE_DEVTO_ID,
                "slug": "wiring-claude-code-and-cursor-hooks-to-catch-pipeline-environment-bugs-before-git-commit-476l",
                "canonical_url": "https://kovallent.com/blog/claude-code-cursor-post-edit-hooks-data-pipelines.html",
                "url": "https://dev.to/kovallent/wiring-claude-code-and-cursor-hooks-to-catch-pipeline-environment-bugs-before-git-commit-476l",
            },
        )
        found = sync.lookup_devto_article(
            sync.HttpClient(self.http),
            live_post,
            api_key=None,
            manifest_entry={"devto_id": LIVE_DEVTO_ID},
        )
        self.assertIsNotNone(found)
        self.assertEqual(found["id"], LIVE_DEVTO_ID)

    def test_dry_run_does_not_create_or_update(self):
        self.http.add("GET", "https://dev.to/api/articles?username=kovallent", 200, [])
        result = sync.sync_devto_post(
            sync.HttpClient(self.http),
            self.post,
            api_key="",
            dry_run=True,
        )
        self.assertEqual(result.action, "dry-run-create")
        self.assertEqual(self.http.methods(), ["GET"])

    def test_dry_run_reports_update_for_live_post(self):
        live_post = sync.load_post(ROOT / "blog" / "posts" / f"{LIVE_SLUG}.md")
        self.http.add(
            "GET",
            f"https://dev.to/api/articles/{LIVE_DEVTO_ID}",
            200,
            {
                "id": LIVE_DEVTO_ID,
                "canonical_url": "https://kovallent.com/blog/claude-code-cursor-post-edit-hooks-data-pipelines.html",
                "url": "https://dev.to/kovallent/wiring-claude-code-and-cursor-hooks-to-catch-pipeline-environment-bugs-before-git-commit-476l",
            },
        )
        result = sync.sync_devto_post(
            sync.HttpClient(self.http),
            live_post,
            api_key="",
            dry_run=True,
            manifest_entry={"devto_id": LIVE_DEVTO_ID},
        )
        self.assertEqual(result.action, "dry-run-update")
        self.assertNotIn("PUT", self.http.methods())
        self.assertNotIn("POST", self.http.methods())


class WorkflowSafetyTests(unittest.TestCase):
    def test_missing_devto_key_skips_live_sync_without_failing(self):
        stdout = io.StringIO()
        env = {key: value for key, value in os.environ.items() if key != "DEVTO_API_KEY"}
        env.pop("HASHNODE_TOKEN", None)
        with mock.patch.dict(os.environ, env, clear=True), mock.patch("sys.stdout", stdout):
            code = sync.main(
                [
                    "--posts-dir",
                    str(ROOT / "blog" / "posts"),
                    "--manifest",
                    str(ROOT / "blog" / "crosspost-manifest.json"),
                    "--slug",
                    LIVE_SLUG,
                ]
            )
        self.assertEqual(code, 0)
        output = stdout.getvalue()
        self.assertIn("DEVTO_API_KEY", output)
        self.assertIn("Skipping live Dev.to sync", output)

    def test_hashnode_stays_off_without_token(self):
        post = load_fixture_post()
        http = FakeHttp()
        http.add("GET", "https://dev.to/api/articles?username=kovallent", 200, [])
        report = sync.sync_posts(
            [post],
            manifest={"posts": {}},
            hashnode_token=None,
            hashnode_publication_id=None,
            devto_api_key=None,
            dry_run=True,
            http=http,
        )
        hashnode = [item for item in report.results if item.platform == "hashnode"]
        self.assertEqual(len(hashnode), 1)
        self.assertEqual(hashnode[0].action, "export-only")
        self.assertFalse(any("gql.hashnode.com" in url or "gql-beta.hashnode.com" in url for _, url, _, _ in http.calls))

    def test_draft_and_opt_out_posts_are_skipped(self):
        draft = load_fixture_post()
        draft.draft = True
        opted_out = load_fixture_post()
        opted_out.slug = "opted-out"
        opted_out.crosspost = False
        report = sync.sync_posts(
            [draft, opted_out],
            manifest={"posts": {}},
            hashnode_token=None,
            hashnode_publication_id=None,
            devto_api_key="test-key",
            dry_run=True,
            http=FakeHttp(),
        )
        self.assertEqual(len(report.skipped), 2)
        self.assertEqual(report.results, [])


if __name__ == "__main__":
    unittest.main()
