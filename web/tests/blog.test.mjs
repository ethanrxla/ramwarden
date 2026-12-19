// The blog (docs/specs/website.md, Blog): posts in content/blog/ become static
// pages, the RSS feed the LinkedIn bot reads, and the sitemap.

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  GENERATED,
  buildRss,
  buildSitemap,
  buildSite,
  escapeXml,
  inline,
  livePosts,
  markdown,
  parsePost,
  renderPost,
  safeHref,
} from "../../scripts/blog/lib.mjs";
import { build, readPosts } from "../../scripts/build-blog.mjs";

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), "../..");

const post = (fields = {}, body = "Hello **world**.") => {
  const f = { title: "A post", description: "What it is about.", date: "2026-12-19", status: "published", ...fields };
  const front = Object.entries(f).map(([k, v]) => `${k}: ${Array.isArray(v) ? `[${v.join(", ")}]` : v}`).join("\n");
  return `---\n${front}\n---\n\n${body}\n`;
};

test("committed blog output matches content/blog/ (run node scripts/build-blog.mjs)", () => {
  assert.deepEqual(build({ check: true }), []);
});

test("every post in content/blog/ parses", () => {
  for (const p of readPosts()) assert.ok(p.title && p.description, p.slug);
});

test("front matter: required fields and limits", () => {
  const p = parsePost(post({ tags: ["memory", "linux"] }), "a-post.md");
  assert.equal(p.slug, "a-post");
  assert.deepEqual(p.tags, ["memory", "linux"]);
  assert.equal(p.author, "Ethan Risden");
  assert.equal(parsePost(post({ title: '"Quoted: with a colon"' }), "q.md").title, "Quoted: with a colon");
  assert.throws(() => parsePost(post(), "Bad Name.md"), /file name/);
  assert.throws(() => parsePost("no front matter", "x.md"), /front matter/);
  assert.throws(() => parsePost(post({ status: "live" }), "x.md"), /status/);
  assert.throws(() => parsePost(post({ date: "Dec 19" }), "x.md"), /date/);
  assert.throws(() => parsePost(post({ description: "x".repeat(171) }), "x.md"), /description/);
  assert.throws(() => parsePost(post({ image: "javascript:alert(1)" }), "x.md"), /image/);
});

test("drafts never reach the site, the feed or the sitemap", () => {
  const draft = parsePost(post({ status: "draft", title: "Secret draft" }), "secret-draft.md");
  const live = parsePost(post({ title: "Live one" }), "live-one.md");
  const files = buildSite([draft, live]);
  assert.ok(files["blog/live-one/index.html"]);
  assert.equal(files["blog/secret-draft/index.html"], undefined);
  for (const f of Object.values(files)) assert.doesNotMatch(f, /secret-draft|Secret draft/);
});

test("duplicate slugs stop the build", () => {
  const a = parsePost(post(), "same.md");
  assert.throws(() => buildSite([a, { ...a }]), /two posts/);
});

test("posts are newest first, then by slug", () => {
  const mk = (slug, date) => parsePost(post({ date }), `${slug}.md`);
  assert.deepEqual(livePosts([mk("b", "2026-01-01"), mk("c", "2026-02-01"), mk("a", "2026-01-01")]).map((p) => p.slug), ["c", "a", "b"]);
});

test("Markdown never passes raw HTML or unsafe links through", () => {
  const html = markdown('<script>alert(1)</script>\n\n<img src=x onerror=alert(1)>\n\n[bad](javascript:alert(1)) [ok](https://example.com) [here](/blog/)');
  assert.doesNotMatch(html, /<script|<img|javascript:/);
  assert.match(html, /<a href="https:\/\/example.com" rel="noopener noreferrer nofollow">ok<\/a>/);
  assert.match(html, /<a href="\/blog\/">here<\/a>/);
  assert.equal(safeHref("//evil.example"), null);
  assert.equal(safeHref("data:text/html,x"), null);
});

test("Markdown subset: headings, lists, code, tables, quotes, emphasis", () => {
  const html = markdown("# Top\n\n## Section\n\n- one\n- two\n\n1. first\n2. second\n\n```bash\necho <hi>\n```\n\n| a | b |\n| --- | --- |\n| `x` | **y** |\n\n> quoted\n\nSome *soft* and **hard** text with `a<b`.");
  assert.match(html, /<h2>Top<\/h2>/, "the page title is the only h1");
  assert.match(html, /<h2>Section<\/h2>/);
  assert.match(html, /<ul><li>one<\/li><li>two<\/li><\/ul>/);
  assert.match(html, /<ol><li>first<\/li><li>second<\/li><\/ol>/);
  assert.match(html, /<pre><code class="language-bash">echo &lt;hi&gt;<\/code><\/pre>/);
  assert.match(html, /<th>a<\/th><th>b<\/th>.*<td><code>x<\/code><\/td><td><strong>y<\/strong><\/td>/s);
  assert.match(html, /<blockquote><p>quoted<\/p><\/blockquote>/);
  assert.match(html, /<em>soft<\/em> and <strong>hard<\/strong> text with <code>a&lt;b<\/code>/);
  assert.equal(inline("2 * 3 * 4"), "2 * 3 * 4");
});

test("RSS: well-formed items the LinkedIn bot can key on", () => {
  const posts = livePosts([
    parsePost(post({ title: "Tom & Jerry <3", tags: ["memory"] }), "tom-and-jerry.md"),
    parsePost(post({ title: "Older", date: "2026-11-01" }), "older.md"),
  ]);
  const rss = buildRss(posts);
  assert.match(rss, /^<\?xml version="1.0" encoding="UTF-8"\?>\n<rss version="2.0"/);
  assert.match(rss, /<title>Tom &amp; Jerry &lt;3<\/title>/);
  assert.match(rss, /<guid isPermaLink="true">https:\/\/ramwarden.com\/blog\/tom-and-jerry\/<\/guid>/);
  assert.match(rss, /<link>https:\/\/ramwarden.com\/blog\/tom-and-jerry\/<\/link>/);
  assert.match(rss, /<pubDate>Sat, 19 Dec 2026 12:00:00 GMT<\/pubDate>/);
  assert.match(rss, /<category>memory<\/category>/);
  assert.match(rss, /<atom:link href="https:\/\/ramwarden.com\/blog\/rss.xml" rel="self"/);
  assert.ok(rss.indexOf("tom-and-jerry") < rss.indexOf("older"), "newest first");
  assert.equal(buildRss(posts), rss, "same input, same bytes");
  assert.doesNotMatch(buildRss([]), /<item>|lastBuildDate/);
  assert.equal(escapeXml("a\u0000b\u000Bc"), "abc");
});

test("sitemap: public pages and live posts, not sign-in pages", () => {
  const map = buildSitemap(livePosts([parsePost(post(), "a-post.md")]));
  for (const p of ["/", "/threat.html", "/privacy.html", "/blog/", "/blog/a-post/"]) {
    assert.match(map, new RegExp(`<loc>https://ramwarden.com${p.replace(/\./g, "\\.")}</loc>`));
  }
  assert.doesNotMatch(map, /account\.html|link\.html|setup\.html/);
});

test("post page: canonical, article tags and JSON-LD that cannot close its script tag", () => {
  const html = renderPost(parsePost(post({ title: "Ends </script> here", tags: ["memory"] }), "x.md"));
  assert.match(html, /<link rel="canonical" href="https:\/\/ramwarden.com\/blog\/x\/">/);
  assert.match(html, /<meta property="og:type" content="article">/);
  assert.match(html, /<meta property="article:tag" content="memory">/);
  const ld = /<script type="application\/ld\+json">(.*?)<\/script>/.exec(html)[1];
  assert.equal(JSON.parse(ld).headline, "Ends </script> here");
  assert.equal(html.match(/<\/script>/g).length, 3, "only the JSON-LD and two analytics tags");
  assert.ok(html.includes(GENERATED));
});

test("the build removes a post's folder when the post goes, and nothing else", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rw-blog-"));
  const content = path.join(dir, "content");
  const web = path.join(dir, "web");
  fs.mkdirSync(content);
  fs.writeFileSync(path.join(content, "kept.md"), post());
  fs.writeFileSync(path.join(content, "gone.md"), post());
  fs.mkdirSync(path.join(web, "blog/handmade"), { recursive: true });
  fs.writeFileSync(path.join(web, "blog/handmade/index.html"), "<p>mine</p>");
  build({ webDir: web, contentDir: content });
  assert.ok(fs.existsSync(path.join(web, "blog/gone/index.html")));
  fs.rmSync(path.join(content, "gone.md"));
  assert.deepEqual(build({ webDir: web, contentDir: content, check: true }).filter((c) => c.includes("gone")), ["blog/gone/ (stale)"]);
  build({ webDir: web, contentDir: content });
  assert.ok(!fs.existsSync(path.join(web, "blog/gone")));
  assert.ok(fs.existsSync(path.join(web, "blog/kept/index.html")));
  assert.ok(fs.existsSync(path.join(web, "blog/handmade/index.html")));
  assert.deepEqual(build({ webDir: web, contentDir: content, check: true }), []);
  fs.rmSync(dir, { recursive: true });
});

test("blog sources follow the site's copy rules", () => {
  const banned = /\b(wazuh|clamav|suricata|ntopng|jev|typesafe|mongodb|oracle)\b|our servers?|ramwarden's servers/i;
  const dir = path.join(ROOT, "content/blog");
  for (const f of fs.readdirSync(dir).filter((f) => f.endsWith(".md"))) {
    const text = fs.readFileSync(path.join(dir, f), "utf8");
    assert.ok(!text.includes(String.fromCharCode(0x2014)), `${f}: em dash`);
    assert.doesNotMatch(text, banned, f);
  }
});

test("home pages link the blog and advertise the feed", () => {
  const index = fs.readFileSync(path.join(ROOT, "web/index.html"), "utf8");
  assert.match(index, /<link rel="alternate" type="application\/rss\+xml" title="RamWarden Blog" href="https:\/\/ramwarden.com\/blog\/rss.xml">/);
  for (const f of ["index.html", "threat.html"]) {
    assert.match(fs.readFileSync(path.join(ROOT, "web", f), "utf8"), /<footer>[\s\S]*<a href="blog\/">Blog<\/a>/, f);
  }
});
