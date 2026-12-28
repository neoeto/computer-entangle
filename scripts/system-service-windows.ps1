param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("install", "enable", "disable", "uninstall", "allow", "revoke", "list", "info")]
    [string]$Action,
    [string]$Value,
    [string]$Binary = (Join-Path $PSScriptRoot "entangle-service.exe")
)

$ErrorActionPreference = "Stop"
$Administrator = [Security.Principal.WindowsBuiltInRole]::Administrator
$Caller = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $Caller.IsInRole($Administrator)) {
    throw "Run this script from an elevated PowerShell."
}

$ServiceName = "ComputerEntangleService"
$Directory = Join-Path $env:ProgramFiles $ServiceName
$ServiceBinary = Join-Path $Directory "entangle-service.exe"
$StateDirectory = Join-Path $Directory "state"
$BinaryCommand = '"{0}" service' -f $ServiceBinary
$FirewallName = "ComputerEntangleSystemService"

function Get-EntangleService {
    $Service = Get-CimInstance -ClassName Win32_Service -Filter "Name='$ServiceName'"
    if ($Service -and $Service.PathName -ne $BinaryCommand) {
        throw "A service with the same name is registered at a different path."
    }
    return $Service
}

function Invoke-EntangleService {
    & $ServiceBinary @args
    if ($LASTEXITCODE -ne 0) {
        throw "entangle-service exited with code $LASTEXITCODE."
    }
}

function Set-InstallPermissions {
    $Admins = [Security.Principal.SecurityIdentifier]::new("S-1-5-32-544")
    $System = [Security.Principal.SecurityIdentifier]::new("S-1-5-18")
    $ServiceAccount = [Security.Principal.NTAccount]::new("NT SERVICE", $ServiceName)
    $Access = [Security.AccessControl.DirectorySecurity]::new()
    $Access.SetOwner($Admins)
    $Access.SetAccessRuleProtection($true, $false)
    foreach ($Principal in @($Admins, $System)) {
        $Access.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $Principal, "FullControl", "ContainerInherit, ObjectInherit", "None", "Allow"
        ))
    }
    $Access.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $ServiceAccount, "ReadAndExecute", "ContainerInherit, ObjectInherit", "None", "Allow"
    ))
    Set-Acl -LiteralPath $Directory -AclObject $Access
}

switch ($Action) {
    "install" {
        if (-not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
            throw "Service executable unavailable: $Binary"
        }
        $Existing = Get-EntangleService
        foreach ($Path in @($Directory, $StateDirectory, $ServiceBinary)) {
            $Item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
            if ($Item -and ($Item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw "Unexpected reparse point: $Path"
            }
        }
        if ($Existing) {
            Stop-Service -Name $ServiceName
        }
        New-Item -ItemType Directory -Force -Path $Directory | Out-Null
        Copy-Item -LiteralPath $Binary -Destination $ServiceBinary -Force
        if (-not $Existing) {
            $Install = Invoke-CimMethod -ClassName Win32_Service -MethodName Create -Arguments @{
                Name = $ServiceName
                DisplayName = "Computer Entangle System Service"
                PathName = $BinaryCommand
                ServiceType = [byte]16
                ErrorControl = [byte]1
                StartMode = "Manual"
                DesktopInteract = $false
                StartName = "NT AUTHORITY\LocalService"
                StartPassword = ""
            }
            if ($Install.ReturnValue -ne 0) {
                throw "Windows service registration failed (code $($Install.ReturnValue))."
            }
        }
        & sc.exe sidtype $ServiceName unrestricted | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Unable to configure the service identity."
        }
        Set-InstallPermissions
        New-Item -ItemType Directory -Force -Path $StateDirectory | Out-Null
        if (-not $Value) { $Value = "$env:COMPUTERNAME (system service)" }
        Invoke-EntangleService init $Value

        if (-not (Get-NetFirewallRule -Name $FirewallName -ErrorAction SilentlyContinue)) {
            New-NetFirewallRule -Name $FirewallName -DisplayName "Computer Entangle System Service" `
                -Direction Inbound -Action Allow -Program $ServiceBinary -Protocol UDP `
                -LocalPort 29482 -RemoteAddress LocalSubnet -Profile Domain, Private | Out-Null
        }
        Set-Service -Name $ServiceName -StartupType Automatic
        Start-Service -Name $ServiceName
    }
    "enable" {
        if (-not (Get-EntangleService)) { throw "Install the service first." }
        Set-Service -Name $ServiceName -StartupType Automatic
        Start-Service -Name $ServiceName
    }
    "disable" {
        if (Get-EntangleService) {
            Set-Service -Name $ServiceName -StartupType Disabled
            Stop-Service -Name $ServiceName
        }
    }
    "uninstall" {
        $Service = Get-EntangleService
        if ($Service) {
            Stop-Service -Name $ServiceName
            $Result = Invoke-CimMethod -InputObject $Service -MethodName Delete
            if ($Result.ReturnValue -ne 0) {
                throw "Windows service removal failed (code $($Result.ReturnValue))."
            }
        }
        if (Get-NetFirewallRule -Name $FirewallName -ErrorAction SilentlyContinue) {
            Remove-NetFirewallRule -Name $FirewallName
        }
    }
    { $_ -in "allow", "revoke" } {
        if (-not $Value) { throw "Specify the paired device public key." }
        Invoke-EntangleService $Action $Value
    }
    default { Invoke-EntangleService $Action }
}
