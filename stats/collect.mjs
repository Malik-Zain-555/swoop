// Turns GitHub's download counts into user numbers. Runs on GitHub every hour (.github/workflows/stats.yml).
//
// The release "counter" has one tiny file for each period and system, such as day-windows.txt. A copy of Swoop
// fetches the "day" file once a day, and the "week", "month" and "new" files when that is its first day of the
// week, of the month, or at all. GitHub only ever adds up, so the count at the start of a period is remembered.

import { readFile, writeFile, mkdir } from "node:fs/promises";
import { pathToFileURL } from "node:url";

export const SYSTEMS = ["windows", "macos", "linux"];
/** Files people install. The rest is hashes, scripts and the command line program. */
const INSTALLERS = { "Swoop.exe": "windows", "Swoop-mac.dmg": "macos", "Swoop-mac.zip": "macos" };
const systemOf = (file) => INSTALLERS[file] ?? (/^swoop.*\.(deb|tar\.gz)$/.test(file) ? "linux" : null);

const day = (t) => new Date(t).toISOString().slice(0, 10);
/** Monday of the week. */
const week = (t) => day(t - ((new Date(t).getUTCDay() + 6) % 7) * 864e5);
const START = { day, week, month: (t) => day(t).slice(0, 7) };
const sum = (o) => Object.values(o).reduce((a, b) => a + b, 0);
const each = (f) => Object.fromEntries(SYSTEMS.map((s) => [s, f(s)]));

/** The new numbers, from all releases and the numbers of last time. */
export function collect(releases, old, now) {
  const downloads = each(() => 0);
  const counter = {};
  for (const r of releases) {
    for (const a of r.assets) {
      if (r.tag_name === "counter") counter[a.name.replace(".txt", "")] = a.download_count;
      else if (systemOf(a.name)) downloads[systemOf(a.name)] += a.download_count;
    }
  }
  const base = {};
  const active = {};
  const history = { ...old?.history };
  for (const [period, start] of Object.entries(START)) {
    const id = start(now);
    const total = each((s) => counter[`${period}-${s}`] ?? 0);
    const before = old?.base?.[period];
    // A new period starts from what was counted when the last one was looked at for the last time.
    base[period] = !before ? { id, from: each(() => 0), last: total } : before.id === id ? { ...before, last: total } : { id, from: before.last, last: total };
    const users = each((s) => Math.max(0, total[s] - base[period].from[s]));
    active[period] = { start: id, users: sum(users), systems: users };
    const all = { ...history[period], [id]: sum(users) };
    history[period] = Object.fromEntries(Object.entries(all).sort().slice(-90));
  }
  const installs = each((s) => counter[`new-${s}`] ?? 0);
  return {
    updated: new Date(now).toISOString(),
    downloads: { total: sum(downloads), systems: downloads },
    installs: { total: sum(installs), systems: installs },
    active,
    history,
    base,
  };
}

const badge = (label, n) => JSON.stringify({ schemaVersion: 1, label, message: n.toLocaleString("en"), color: "ff8f55" });

async function main(folder) {
  const { GITHUB_REPOSITORY: repo, GH_TOKEN: token } = process.env;
  const releases = [];
  for (let page = 1; ; page++) {
    const r = await fetch(`https://api.github.com/repos/${repo}/releases?per_page=100&page=${page}`, { headers: { authorization: `Bearer ${token}` } });
    if (!r.ok) throw new Error(`GitHub says ${r.status}`);
    const some = await r.json();
    releases.push(...some);
    if (some.length < 100) break;
  }
  // Only a missing file means a first run. A broken one must not wipe the history.
  const old = await readFile(`${folder}/stats.json`, "utf8").then(JSON.parse, (e) => { if (e.code === "ENOENT") return null; throw e; });
  const s = collect(releases, old, Date.now());
  await mkdir(folder, { recursive: true });
  await writeFile(`${folder}/stats.json`, JSON.stringify(s, null, 1));
  await writeFile(`${folder}/month.json`, badge("users this month", s.active.month.users));
  await writeFile(`${folder}/today.json`, badge("users today", s.active.day.users));
  await writeFile(`${folder}/downloads.json`, badge("downloads", s.downloads.total));
  console.log(JSON.stringify({ downloads: s.downloads, installs: s.installs, active: s.active }));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await main(process.argv[2]);
