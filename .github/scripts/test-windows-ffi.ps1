param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('x86', 'x64')]
    [string]$Architecture,

    # A DLL extracted from a built package. It must be the build output, byte for byte.
    [string]$PackagedDll
)

$ErrorActionPreference = 'Stop'
$expectedBits = if ($Architecture -eq 'x86') { 32 } else { 64 }
if ([IntPtr]::Size * 8 -ne $expectedBits) {
    throw "Expected a $expectedBits-bit process for $Architecture"
}

$target = if ($Architecture -eq 'x86') { 'i686-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
$dll = (Resolve-Path -LiteralPath "$PSScriptRoot\..\..\target\$target\release\statsig_ffi.dll").Path

$hash = (Get-FileHash -LiteralPath $dll).Hash
foreach ($staged in @(
    "$PSScriptRoot\..\..\statsig-java\src\main\resources\native\$target\statsig_ffi.dll",
    "$PSScriptRoot\..\..\statsig-dotnet\runtimes\win-$Architecture\native\libstatsig_ffi.dll"
)) {
    if ((Get-FileHash -LiteralPath $staged).Hash -ne $hash) {
        throw "Staged DLL differs from the $Architecture build at $staged"
    }
}

$source = 'build output'
if ($PackagedDll) {
    $packaged = (Resolve-Path -LiteralPath $PackagedDll).Path
    if ((Get-FileHash -LiteralPath $packaged).Hash -ne $hash) {
        throw "Packaged DLL differs from the $Architecture build at $packaged"
    }
    $dll = $packaged
    $source = 'packaged DLL'
}

# Use the exact build output and C ABI. Creating a user requires no SDK key or network.
Add-Type -TypeDefinition @"
using System.Runtime.InteropServices;
public static class StatsigSmoke {
    [DllImport(@"$dll", CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
    public static extern ulong statsig_user_create_from_data([MarshalAs(UnmanagedType.LPStr)] string json);

    [DllImport(@"$dll", CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
    public static extern void statsig_user_release(ulong user);
}
"@

$handle = [StatsigSmoke]::statsig_user_create_from_data('{"userID":"windows-smoke"}')
if ($handle -eq 0) {
    throw "Failed to create a user via $dll"
}
[StatsigSmoke]::statsig_user_release($handle)
Write-Host "Created and released a user in a $expectedBits-bit process using $source $dll (SHA256 $hash)"
