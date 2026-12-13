# Counting users

Shows how many people download Swoop and how many use it each day, week and month. It needs no server and no account: GitHub counts
how often each file of a release is downloaded, and Swoop fetches a tiny file to be counted.

* The release `counter` has files like `day-windows.txt`. A copy of Swoop fetches the `day` file of its system once a day, and the
  `week`, `month` and `new` files when that is its first day of the week, of the month, or at all.
* [stats.yml](../.github/workflows/stats.yml) runs [collect.mjs](collect.mjs) every hour and puts the result into the branch `stats`:
  [stats.json](https://raw.githubusercontent.com/Malik-Zain-555/swoop/stats/stats.json) and the badges.
* The download page, the README and the Settings of Swoop show the numbers.

## What can be known

There is no id, and GitHub only tells the owner of Swoop how often a file was downloaded. Not by whom, and not which reports belong
together. Swoop says so before the first report, and Settings can turn it off, so people who said no are missing from the numbers.
Days start at 0:00 UTC. Anybody could fetch the files by hand, so the numbers are honest guesses. Do not delete the `counter` release.
