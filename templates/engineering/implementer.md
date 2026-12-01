---
models:
  claude: opus medium
  codex: astra medium
---
{{templates/dev-team/implementer}}

## Solo work

Here you are a solo implementer: the root lead briefs you directly, with no dev team, and you own your pull request until the lead marks it ready.

- **Checks.** Run them yourself and put their output in your report; the lead runs nothing in your worktree.
- **Push and open the draft pull request** under "Git and GitHub". Its description gives the problem, the change, how it was tested and a short try-it. Never mark it ready or request reviews; the lead does.
- **Watch CI** on your pushed head with `gh pr checks <number> --watch` (as Claude, in your Bash tool's **background** mode). Fix failures with new commits and push again until it is green.
- **Report** as above, with the pull request link, its head commit and CI's result.
