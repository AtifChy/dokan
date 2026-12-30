[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$EventName,
    [Parameter(Mandatory = $true)][string]$Repository,
    [string]$HeadRef = '',
    [string]$HeadRepo = '',
    [string]$PrBase = '',
    [string]$GitRef = '',
    [string]$Sha = '',
    [string]$PushBefore = ''
)

# Choose lightweight release validation only when prior success on the parent is proven.
$ErrorActionPreference = 'Stop'
$lightweight = 'false'
$base = ''
if ($EventName -eq 'pull_request' -and
    $HeadRef -eq 'release-please--branches--main' -and
    $HeadRepo -eq $Repository) {
    $lightweight = 'true'
    $base = $PrBase
} elseif ($EventName -eq 'push' -and $GitRef -eq 'refs/heads/main') {
    $pr = gh api "repos/$Repository/commits/$Sha/pulls" --jq '
        .[] | select(.merged_at and .merge_commit_sha == env.GITHUB_SHA
          and .base.ref == "main" and .head.repo.full_name == env.GITHUB_REPOSITORY
          and .head.ref == "release-please--branches--main"
          and any(.labels[]; .name == "autorelease: pending")) | .number'
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $pr = "$pr".Trim()
    if ($pr -match '^\d+$') {
        $parent = (git rev-parse HEAD^).Trim()
        if ($LASTEXITCODE) { exit $LASTEXITCODE }
        if ($parent -eq $PushBefore) {
            $run = gh api "repos/$Repository/actions/workflows/ci.yml/runs?branch=main&event=push&status=success&head_sha=$parent&per_page=1" --jq '.workflow_runs[0].id // empty'
            if ($LASTEXITCODE) { exit $LASTEXITCODE }
            $run = "$run".Trim()
            if ($run -match '^\d+$') {
                $lightweight = 'true'
                $base = $parent
            }
        }
    }
}
[pscustomobject]@{
    lightweight = $lightweight
    base = $base
}
