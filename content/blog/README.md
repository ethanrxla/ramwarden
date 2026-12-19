# Blog posts

One Markdown file per post. The file name is the address: `why-rss-lies.md`
becomes `https://ramwarden.com/blog/why-rss-lies/`.

```markdown
---
title: Why RSS lies about your browser
description: One sentence for search results, link previews and the RSS feed (170 characters at most).
date: 2026-12-19
status: draft
tags: [memory, linux]
---

Body in Markdown: ## headings, lists, > quotes, ``` code, | tables |, `code`,
**bold**, *italic* and [links](https://example.com). Raw HTML is not allowed.
```

- `status: draft` stays off the site. Change it to `published` to publish.
- Optional: `author` (defaults to Ethan Risden) and `image` (https address or
  a path on the site, used for link previews).
- No em dashes: the site's tests reject them.

Then build and commit what it writes:

```bash
node scripts/build-blog.mjs
node --test web/tests/*.test.mjs
```

A push to `main` deploys ramwarden.com, and the post shows up in
`https://ramwarden.com/blog/rss.xml`, which the LinkedIn bot reads.
