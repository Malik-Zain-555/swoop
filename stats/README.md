# Counting users

A small service that shows how many people use Swoop each day, week and month. It needs a free Cloudflare account.

```
cd stats
npx wrangler login
npx wrangler d1 create swoop-stats          # put the printed id into wrangler.toml
npx wrangler d1 execute swoop-stats --remote --file schema.sql
npx wrangler deploy                         # prints the address
```

On GitHub, add the address (without a slash at the end) as a repository variable named `SWOOP_STATS_URL`, under Settings,
Secrets and variables, Actions, Variables. Versions built after that take part. Open the address to see the numbers.

For a badge in the README: `![users](https://img.shields.io/endpoint?url=ADDRESS/badge.json)`

## What is sent

Once a day: the version, `windows`, `linux` or `macos`, and whether it is the first report of this week, this month and at
all. There is no id, and the service keeps no addresses. Swoop asks before the first report, and Settings can turn it off.
The numbers are honest guesses: anybody could send made-up reports.
