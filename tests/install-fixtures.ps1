# Copies the test extensions into the app's Extensions folder.
# Run it before launching the app, then restart the app.
$root = Join-Path $env:APPDATA "app.search.windows\Extensions"
New-Item -ItemType Directory -Force -Path $root | Out-Null
Copy-Item -Recurse -Force "$PSScriptRoot\fixtures\test-extension" $root
Write-Output "Installed test-extension into $root"
