# Update only the release branch in a clean CI checkout of the tested main commit.
param([Parameter(Mandatory)][string]$Base)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/release-files.ps1"

if ((git rev-parse HEAD) -ne $Base -or (git status --porcelain)) { throw 'Expected a clean CI checkout' }
$branch = 'release-please--branches--main'
git fetch origin "refs/heads/$branch" refs/heads/main:refs/remotes/origin/main
$head = git rev-parse FETCH_HEAD
if ((git rev-parse origin/main) -ne $Base) {
    Write-Host 'A newer main commit superseded this run.'
    return
}

# Release Please can leave the branch behind main after CI or documentation changes.
$fork = git merge-base $Base $head
$unexpected = git diff --no-renames --name-only $fork $head | Where-Object { $_ -cnotin $ReleaseFiles }
if ($unexpected) { throw "Unexpected changes on the release branch: $unexpected" }
git restore --source=$head -- .release-please-manifest.json
./scripts/prepare-release.ps1 -Base $Base
git add -- $ReleaseFiles
$tree = git write-tree
if ($tree -eq (git rev-parse "$head^{tree}")) { return }

# Keep the push fast-forward and record main as merged when the PR was behind.
$parents = @('-p', $head)
if ($fork -ne $Base) { $parents += @('-p', $Base) }
git config user.name 'github-actions[bot]'
git config user.email '41898282+github-actions[bot]@users.noreply.github.com'
$commit = git commit-tree $tree @parents -m 'chore(release): synchronize workspace and changelog'
git push origin "${commit}:refs/heads/$branch"
