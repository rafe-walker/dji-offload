# Mac runner (optional)

**ELI5.** GitHub can ask your Mac to do a job on a timer, like an alarm clock that rings a robot. The robot here is a small program called the *runner*. It lives on your Mac, calls GitHub every few seconds ("anything for me?"), and when the alarm rings it runs `dji-offload nightly`. You do not need this: `dji-offload install --nightly` already runs the job on a timer without GitHub. This is only here if you would rather have GitHub's schedule and run history.

**The one rule that matters.** Use a **private** repository for this, never a public one. Anyone in the world can open a pull request against a public repo, and a runner on a public repo can run a stranger's code on your Mac. `install-runner.sh` checks and refuses to register against a public repo.

## What is here

- `install-runner.sh OWNER/REPO` downloads the official `actions/runner` (macOS arm64), checks its SHA-256 against the value in that release's notes, registers it with the label `dji-offload-mac` and installs it as a launchd service. The registration token is read from **stdin** (never put on the command line or in a file).
- `uninstall-runner.sh` stops and removes the service and deregisters the runner (token from stdin again).
- `nightly-drafts.yml` is a workflow to copy into the private repo as `.github/workflows/nightly-drafts.yml`. It runs on a schedule and by hand, on this runner only, runs `dji-offload nightly`, and uploads nothing anywhere. It is deliberately not in this repo's `.github/workflows`.

## How to set it up (when you decide to)

1. Make a private repo (for example `YOU/dji-offload-ops`) and copy `nightly-drafts.yml` into its `.github/workflows/`.
2. In that repo: Settings, Actions, Runners, New self-hosted runner, copy the registration token (it expires in an hour).
3. On the Mac, run `./install-runner.sh YOU/dji-offload-ops` and paste the token when asked.
4. Run the workflow once by hand (Actions, Nightly drafts, Run workflow).

To remove it: get a removal token from the same Runners page and run `./uninstall-runner.sh YOU/dji-offload-ops`.

## Good to know

- The Mac must be awake, logged in and on power at the scheduled time. `nightly` skips on battery or when the disk is nearly full.
- `dji-offload` must be installed for the user the runner runs as (`dji-offload install`).
- The runner and the LaunchAgent do the same job. Use one of them, not both.
