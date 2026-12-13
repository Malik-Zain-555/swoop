// Counts Swoop users for a day, a week and a month. Runs on Cloudflare Workers with a D1 database.
//
// A copy of Swoop reports at most once a day and says itself whether that is its first report of the week or
// the month. So there is nothing here that could tell one user from another: no ids, and addresses are not kept.

const SYSTEMS = ["windows", "linux", "macos"];

const day = (t) => new Date(t).toISOString().slice(0, 10);
const month = (t) => day(t).slice(0, 7);
/** The Monday that starts the week. */
const week = (t) => day(t - ((new Date(t).getUTCDay() + 6) % 7) * 864e5);

const add = (db, period, what) =>
  db.prepare("INSERT INTO counts (period, what, n) VALUES (?1, ?2, 1) ON CONFLICT (period, what) DO UPDATE SET n = n + 1").bind(period, what);

async function ping(url, db, now) {
  const q = url.searchParams;
  const version = q.get("v") ?? "";
  const os = q.get("os") ?? "";
  if (!/^\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(version) || !SYSTEMS.includes(os)) return new Response("bad report", { status: 400 });
  const d = "d" + day(now);
  const all = [add(db, d, "users"), add(db, d, "os " + os), add(db, d, "version " + version)];
  if (q.get("week") === "1") all.push(add(db, "w" + week(now), "users"));
  if (q.get("month") === "1") all.push(add(db, "m" + month(now), "users"), add(db, "m" + month(now), "os " + os));
  if (q.get("new") === "1") all.push(add(db, "all", "installs"));
  await db.batch(all);
  return new Response(null, { status: 204 });
}

async function numbers(db, now) {
  const one = async (period, what = "users") => (await db.prepare("SELECT n FROM counts WHERE period = ?1 AND what = ?2").bind(period, what).first())?.n ?? 0;
  const { results } = await db.prepare("SELECT substr(period, 2) AS day, n FROM counts WHERE what = 'users' AND period LIKE 'd%' ORDER BY period DESC LIMIT 60").all();
  const split = await db.prepare("SELECT what, n FROM counts WHERE period = ?1 AND what LIKE 'os %'").bind("m" + month(now)).all();
  return {
    today: await one("d" + day(now)),
    this_week: await one("w" + week(now)),
    this_month: await one("m" + month(now)),
    installs: await one("all", "installs"),
    systems_this_month: Object.fromEntries(split.results.map((r) => [r.what.slice(3), r.n])),
    days: results.reverse(),
  };
}

const PAGE = (s) => `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Swoop users</title>
<style>body{margin:0;padding:6vw;background:#12131c;color:#f1f2f8;font:17px "Segoe UI",system-ui,sans-serif}h1{margin:0 0 1em}
dl{display:flex;flex-wrap:wrap;gap:1.5em 4em;margin:0 0 3em}dt{color:#a2a8be}dd{margin:0;font-size:2.6em;font-weight:600}
.bars{display:flex;align-items:flex-end;gap:3px;height:180px}.bars i{flex:1;min-height:2px;background:#ffa352;border-radius:3px 3px 0 0}small{color:#a2a8be}</style>
<h1>Swoop users</h1><dl>${[["Today", s.today], ["This week", s.this_week], ["This month", s.this_month], ["Installs", s.installs]].map(([k, v]) => `<div><dt>${k}</dt><dd>${v}</dd></div>`).join("")}</dl>
<div class="bars" role="img" aria-label="Users each day">${s.days.map((d) => `<i title="${d.day}: ${d.n}" style="height:${(100 * d.n) / Math.max(1, ...s.days.map((x) => x.n))}%"></i>`).join("")}</div>
<small>Users each day, last 60 days. Days start at 0:00 UTC.</small></html>`;

export default {
  async fetch(request, env, _ctx, now = Date.now()) {
    const url = new URL(request.url);
    if (url.pathname === "/ping") return request.method === "POST" ? ping(url, env.DB, now) : new Response("POST only", { status: 405 });
    const s = await numbers(env.DB, now);
    const headers = { "cache-control": "max-age=300", "access-control-allow-origin": "*" };
    if (url.pathname === "/stats.json") return Response.json(s, { headers });
    // For the README: https://img.shields.io/endpoint?url=<address>/badge.json
    if (url.pathname === "/badge.json") return Response.json({ schemaVersion: 1, label: "active users this month", message: String(s.this_month), color: "orange" }, { headers });
    if (url.pathname === "/") return new Response(PAGE(s), { headers: { ...headers, "content-type": "text/html; charset=utf-8" } });
    return new Response("not found", { status: 404 });
  },
};
