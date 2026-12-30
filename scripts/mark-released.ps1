# Recover published PRs before Release Please checks for pending releases.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/release-files.ps1"
$merged = gh pr list --base main --head release-please--branches--main --state merged `
    --label 'autorelease: pending' --limit 100 --json number,isCrossRepository,labels,mergeCommit | ConvertFrom-Json
$ensuredTaggedLabel = $false
foreach ($pr in $merged) {
    if ($pr.isCrossRepository -or 'autorelease: pending' -notin $pr.labels.name) { continue }

    $sha = $pr.mergeCommit.oid
    $version = (git show "${sha}:.release-please-manifest.json" | ConvertFrom-Json).'.'
    if (!(Test-ReleaseVersion $version)) { throw "Invalid release version at $sha" }
    $tag = "v$version"
    if ((git cat-file -t "refs/tags/$tag") -ne 'tag' -or
        (git rev-parse "refs/tags/$tag^{commit}") -ne $sha) {
        throw "Expected annotated tag $tag at the merge of PR #$($pr.number)"
    }
    $release = gh release view $tag --json isDraft,isPrerelease,publishedAt,assets | ConvertFrom-Json
    $assets = ($release.assets | Where-Object state -eq 'uploaded').name
    if ($release.isDraft -or $release.isPrerelease -ne $version.Contains('-rc') -or
        !$release.publishedAt -or 'SHA256SUMS' -notin $assets -or
        "dokan-$version-x86_64-pc-windows-msvc.zip" -notin $assets) {
        throw "Finish publishing $tag before preparing another release"
    }

    if (!$ensuredTaggedLabel) {
        $known = gh label list --search autorelease --json name --jq '.[].name'
        if ('autorelease: tagged' -notin $known) {
            gh label create 'autorelease: tagged' --color ededed
        }
        $ensuredTaggedLabel = $true
    }
    gh pr edit $pr.number --add-label 'autorelease: tagged' --remove-label 'autorelease: pending'
}
