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
ARG DOKAN_PROFILE=release
COPY target/${DOKAN_PROFILE}/dokan.exe target/${DOKAN_PROFILE}/dokan-shim.exe scripts/smoke-packages.ps1 C:/smoke/
ENV DOKAN_CONTAINER_SMOKE=1
USER ContainerUser
ENTRYPOINT ["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", "C:\\smoke\\smoke-packages.ps1"]
