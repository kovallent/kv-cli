# Blog posts

Markdown in `posts/` is the source used to syndicate articles to Dev.to and to export Hashnode copy.

Each file is `posts/<slug>.md`. The public URL is always `https://www.kovallent.com/blog/<slug>.html`.

```yaml
---
title: Post title
subtitle: One-line summary
description: One-line summary
slug: post-slug
date: 2026-12-21
tags: [python, dataengineering, ai, cursor]
draft: false
crosspost: true
---
```

Set `draft: true` or `crosspost: false` to keep a post off Dev.to and out of the Hashnode export.

See [docs/blog-crosspost.md](../docs/blog-crosspost.md) for secrets, dry runs, and the Hashnode paste workflow.
