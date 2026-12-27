# escape=`
FROM mcr.microsoft.com/windows/servercore:ltsc2025
USER ContainerAdministrator
WORKDIR C:/smoke
SHELL ["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
# Both MSVC release binaries import VCRUNTIME140.dll, absent on Server Core.
RUN $ErrorActionPreference = 'Stop'; `
    $ProgressPreference = 'SilentlyContinue'; `
    Invoke-WebRequest -UseBasicParsing https://aka.ms/vs/17/release/vc_redist.x64.exe -OutFile redist.exe; `
    $signature = Get-AuthenticodeSignature .\redist.exe; `
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notlike 'CN=Microsoft Corporation,*') { throw 'Invalid Visual C++ redistributable signature' }; `
    $process = Start-Process .\redist.exe -ArgumentList '/install /quiet /norestart' -Wait -PassThru; `
    if ($process.ExitCode -ne 0) { throw "Visual C++ runtime installation failed: $($process.ExitCode)" }; `
    Remove-Item .\redist.exe
COPY target/release/dokan.exe target/release/dokan-shim.exe scripts/smoke-global.ps1 C:/smoke/
ENV DOKAN_ROOT=C:/smoke/user DOKAN_CONTAINER_SMOKE=1
ENTRYPOINT ["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", "C:\\smoke\\smoke-global.ps1"]
