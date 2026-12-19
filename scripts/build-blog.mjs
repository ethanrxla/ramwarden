#!/usr/bin/env node
// Builds the blog from content/blog/*.md into web/ (see scripts/blog/lib.mjs).
//
//   node scripts/build-blog.mjs           write web/blog/, web/blog/rss.xml, web/sitemap.xml, web/robots.txt
//   node scripts/build-blog.mjs --check   exit 1 if any of them is out of date (CI and the web tests run this)
//
// Run it after adding or editing a post and commit what it writes: the site has
// no build step, so the committed files are what ramwarden.com serves.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { GENERATED, buildSite, parsePost } from "./blog/lib.mjs";

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");

export function readPosts(contentDir = path.join(ROOT, "content/blog")) {
  if (!fs.existsSync(contentDir)) return [];
  return fs
    .readdirSync(contentDir)
    .filter((f) => f.endsWith(".md") && f !== "README.md")
    .sort()
    .map((f) => parsePost(fs.readFileSync(path.join(contentDir, f), "utf8"), f));
}

// Post folders under web/blog/ that the build wrote earlier but no longer owns
// (the post was removed or went back to draft).
function staleDirs(webDir, files) {
  const blogDir = path.join(webDir, "blog");
  if (!fs.existsSync(blogDir)) return [];
  return fs
    .readdirSync(blogDir, { withFileTypes: true })
    .filter((e) => e.isDirectory() && !files[`blog/${e.name}/index.html`])
    .map((e) => path.join(blogDir, e.name))
    .filter((dir) => {
      const index = path.join(dir, "index.html");
      return fs.existsSync(index) && fs.readFileSync(index, "utf8").includes(GENERATED);
    });
}

// Returns the relative paths that differ from what is on disk.
export function build({ webDir = path.join(ROOT, "web"), contentDir, check = false } = {}) {
  const files = buildSite(readPosts(contentDir));
  const changed = [];
  for (const [rel, content] of Object.entries(files)) {
    const file = path.join(webDir, rel);
    const current = fs.existsSync(file) ? fs.readFileSync(file, "utf8") : null;
    if (current === content) continue;
    changed.push(rel);
    if (!check) {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, content);
    }
  }
  for (const dir of staleDirs(webDir, files)) {
    changed.push(`${path.relative(webDir, dir)}/ (stale)`);
    if (!check) fs.rmSync(dir, { recursive: true });
  }
  return changed;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const check = process.argv.includes("--check");
  const changed = build({ check });
  if (check && changed.length) {
    console.error(`Blog output is out of date. Run: node scripts/build-blog.mjs\n  ${changed.join("\n  ")}`);
    process.exit(1);
  }
  console.log(changed.length ? `${check ? "Out of date" : "Wrote"}:\n  ${changed.join("\n  ")}` : "Blog is up to date.");
}
