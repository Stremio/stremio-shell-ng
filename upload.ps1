$tag = $(git describe --tags --abbrev=0)

foreach ($installer in (get-item .\StremioSetup*.exe)) {
    if ($tag.StartsWith("v$($installer.VersionInfo.ProductVersion.Trim())")) {
        aws s3 cp --acl public-read "$installer" s3://stremio-artifacts/stremio-shell-ng/$tag/
    }
}
gh workflow run publish-descriptor.yml -R Stremio/stremio-updater -f product=stremio-shell-ng -f tag=$tag -f action=rc
