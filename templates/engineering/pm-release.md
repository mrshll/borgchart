Prepare release drafts for each assigned repository.

- **Release notes.** For each repository, list what merged to its default branch since its last covered merge: `gh pr list -R <owner>/<repo> --state merged --base <default branch>` and each pull request's description. Group entries by repository in `$BORGCHART_NOTES/pm/release-notes-<today, UTC>.md`:
  - **Steps to do** first: list the exact commands in order, using resume for model or effort changes and a fresh start for each member whose role text changed, after writing its notes or handoff. Say "none" when there are none.
  - Anything breaking, marked **Breaking**, next.
  - **What changed**, **Fixes**, **Known issues**: one line each, in plain words, with the pull request number. Say what a user can now do, not how it was built. Leave out internal refactors and test-only changes.
- **Rollout steps.** When the steps touch running teams, also draft `$BORGCHART_NOTES/pm/rollout-<today, UTC>.md` for the person or agent who will carry them out: what changes, then numbered steps, each with the exact command and an `Expect:` line saying what its output must show, and when to stop and report. Take the commands from the merged pull requests' descriptions and the docs; if you have not seen a command's output, say so beside it instead of guessing what to expect.
- When a draft needs review, tell the lead: `Release draft: <absolute path(s)>, <n> pull requests, <breaking: none | which>.` With nothing merged, skip the draft and log `Release draft: nothing merged since <date>.`
