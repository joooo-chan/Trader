#!/usr/bin/env node
/**
 * tools/search.mjs — поиск в вебе без API-ключей, без MCP, без npm-зависимостей.
 * Только встроенный fetch (Node 18+).
 *
 * Использование:
 *   node tools/search.mjs "hyperliquid btc volume"
 *   node tools/search.mjs "запрос" --n 15 --json
 *   node tools/search.mjs "запрос" --site ddg|bing|all
 *   node tools/search.mjs --fetch https://example.com
 *
 * Движки:
 *   ddg  — DuckDuckGo HTML (+ автоматический fallback на lite при лимите)
 *   bing — Bing RSS (структурированный, но иногда отдаёт мусор не по теме → фильтруется)
 *
 * Вся выдача проходит фильтр релевантности: результаты, где нет ни одного слова
 * из запроса, отбрасываются (иначе Bing иногда подсовывает случайную ленту).
 */

const UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
  "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function clean(s) {
  return String(s)
    .replace(/<!\[CDATA\[([\s\S]*?)\]\]>/g, "$1")
    .replace(/<[^>]+>/g, "")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'")
    .replace(/&nbsp;/g, " ")
    .replace(/&mdash;/g, "—")
    .replace(/&amp;/g, "&")
    .replace(/\s+/g, " ")
    .trim();
}

function unwrap(href) {
  let h = clean(href);
  const m = h.match(/[?&]uddg=([^&]+)/);
  if (m) {
    try {
      h = decodeURIComponent(m[1]);
    } catch {}
  }
  if (h.startsWith("//")) h = "https:" + h;
  return h;
}

async function get(url, accept = "text/html") {
  const res = await fetch(url, {
    headers: {
      "User-Agent": UA,
      Accept: accept,
      "Accept-Language": "en-US,en;q=0.9,ru;q=0.8",
    },
    signal: AbortSignal.timeout(25000),
    redirect: "follow",
  });
  return { status: res.status, text: await res.text() };
}

/* ---------------- DuckDuckGo ---------------- */

function parseDdg(html) {
  const items = [];
  const linkRe =
    /<a\b[^>]*class=["'](?:result__a|result-link)["'][^>]*>([\s\S]*?)<\/a>|<a\b[^>]*class=["'](?:result__a|result-link)["'][^>]*?href="([^"]+)"[^>]*>([\s\S]*?)<\/a>/g;

  // Универсальный разбор: ищем теги <a> с нужным классом в любом порядке атрибутов
  const tagRe = /<a\b([^>]*)>([\s\S]*?)<\/a>/g;
  let m;
  while ((m = tagRe.exec(html))) {
    const attrs = m[1];
    if (!/class=["'](?:result__a|result-link)["']/.test(attrs)) continue;
    const hrefM = attrs.match(/href=["']([^"]+)["']/);
    if (!hrefM) continue;
    items.push({ title: clean(m[2]), url: unwrap(hrefM[1]), snippet: "" });
  }

  const snippetRe = /<(?:a|td|div)\b[^>]*class=["'](?:result__snippet|result-snippet)["'][^>]*>([\s\S]*?)<\/(?:a|td|div)>/g;
  const snippets = [];
  while ((m = snippetRe.exec(html))) snippets.push(clean(m[1]));

  return items.map((it, i) => ({ ...it, snippet: snippets[i] || "" }));
}

async function ddg(q, n) {
  const url = `https://html.duckduckgo.com/html/?q=${encodeURIComponent(q)}`;
  let { status, text } = await get(url);
  let items = status === 200 ? parseDdg(text) : [];

  // лимит/капча → пробуем lite-версию
  if (!items.length || status === 202) {
    await sleep(1200);
    const lite = await get(`https://lite.duckduckgo.com/lite/?q=${encodeURIComponent(q)}`);
    if (lite.status === 200) items = parseDdg(lite.text);
    if (!items.length) throw new Error(`ddg${status && status !== 200 ? " " + status : ""} без результатов`);
  }
  return items.slice(0, n);
}

/* ---------------- Bing RSS ---------------- */

async function bing(q, n) {
  const url = `https://www.bing.com/search?q=${encodeURIComponent(q)}&format=rss`;
  const { status, text } = await get(url, "application/rss+xml, application/xml, text/xml");
  if (status !== 200) throw new Error(`bing ${status}`);
  const items = [];
  const re = /<item>([\s\S]*?)<\/item>/g;
  let m;
  while ((m = re.exec(text)) && items.length < n * 2) {
    const block = m[1];
    const grab = (tag) => {
      const t = block.match(new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`));
      return t ? clean(t[1]) : "";
    };
    const link = grab("link");
    if (link) items.push({ title: grab("title"), url: link, snippet: grab("description") });
  }
  if (!items.length) throw new Error("bing пустой RSS");
  return items.slice(0, n);
}

/* ---------------- релевантность ---------------- */

const STOP = new Set([
  "the", "and", "for", "with", "from", "что", "как", "для", "или", "это", "при",
  "the", "a", "an", "of", "in", "on", "to", "is", "are", "vs",
]);

function tokens(q) {
  return q
    .toLowerCase()
    .split(/[^a-zа-я0-9ё]+/i)
    .filter((w) => w.length > 2 && !STOP.has(w));
}

function relevance(q, item) {
  const hay = `${item.title} ${item.snippet} ${item.url}`.toLowerCase();
  const t = tokens(q);
  if (!t.length) return 1;
  let hit = 0;
  for (const w of t) if (hay.includes(w)) hit++;
  return hit / t.length;
}

/* ---------------- CLI ---------------- */

const args = process.argv.slice(2);
const flag = (name, def) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : def;
};
const has = (name) => args.includes(name);
const outJson = has("--json");
const site = flag("--site", "all");
const N = Math.max(1, parseInt(flag("--n", "10"), 10) || 10);

const fetchIdx = args.indexOf("--fetch");
if (fetchIdx >= 0) {
  const target = args[fetchIdx + 1];
  if (!target) {
    console.error("нужен URL: --fetch https://...");
    process.exit(1);
  }
  const { status, text } = await get(target);
  const titleM = text.match(/<title[^>]*>([\s\S]*?)<\/title>/i);
  const body = clean(
    text
      .replace(/<script[\s\S]*?<\/script>/gi, " ")
      .replace(/<style[\s\S]*?<\/style>/gi, " ")
      .replace(/<noscript[\s\S]*?<\/noscript>/gi, " ")
  ).slice(0, 12000);
  if (outJson) console.log(JSON.stringify({ status, url: target, title: titleM ? clean(titleM[1]) : "", text: body }, null, 2));
  else console.log(`[${status}] ${titleM ? clean(titleM[1]) : ""}\n${target}\n\n${body}`);
  process.exit(0);
}

const query = args
  .filter((a, i) => !a.startsWith("--") && args[i - 1] !== "--site" && args[i - 1] !== "--n")
  .join(" ")
  .trim();

if (!query) {
  console.error('нужен запрос: node tools/search.mjs "что искать"');
  process.exit(1);
}

const found = [];
const errors = [];

async function run(name, fn) {
  try {
    const r = await fn();
    for (const it of r) found.push({ engine: name, ...it });
  } catch (e) {
    errors.push(`${name}: ${e.message}`);
  }
}

if (site === "all" || site === "ddg") await run("ddg", () => ddg(query, N));
if (site === "all" || site === "bing") await run("bing", () => bing(query, N));

const seen = new Set();
const filtered = [];
for (const r of found) {
  const key = r.url.replace(/\/$/, "");
  if (!r.url || seen.has(key)) continue;
  if (relevance(query, r) < 0.34) continue; // мусор не по теме
  seen.add(key);
  filtered.push(r);
}

filtered.sort((a, b) => relevance(query, b) - relevance(query, a));

if (outJson) {
  console.log(JSON.stringify({ query, results: filtered.slice(0, N), errors }, null, 2));
} else {
  if (!filtered.length) console.log(`Ничего не найдено.${errors.length ? " Ошибки: " + errors.join("; ") : ""}`);
  filtered.slice(0, N).forEach((r, i) => {
    console.log(`${i + 1}. ${r.title}`);
    console.log(`   ${r.url}`);
    if (r.snippet) console.log(`   ${r.snippet.slice(0, 260)}`);
    console.log("");
  });
  if (errors.length && filtered.length) console.error(`(движки с ошибкой: ${errors.join("; ")})`);
}
