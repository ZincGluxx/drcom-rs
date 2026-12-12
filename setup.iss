; DrCom 校园网助手（Rust 版） - Inno Setup 安装脚本
;
; 构建流程:
;   1. cd drcom-rs
;   2. cargo build --release --offline
;   3. ISCC.exe setup.iss
;
; 与 C# 版 (setup.iss) 使用不同的 AppId 和安装目录，两者可以共存；
; 本地 UDP 端口默认自动分配；校园网账号仍可能限制同时在线的设备数。

; CI passes /DMyAppVersion, /DMyAppFileVersion, /DBinaryDir, /DPackageDir,
; /DOutputPath and /DOutputName. Plain `ISCC setup.iss` still uses target/release;
; its version comes from the GUI executable's Cargo-generated version resource.
#ifndef BinaryDir
  #define BinaryDir SourcePath + "target\release"
#endif
#ifndef PackageDir
  #define PackageDir SourcePath
#endif
#ifndef MyAppVersion
  #define MyAppVersion GetFileProductVersion(BinaryDir + "\drcom-campus.exe")
#endif
#if MyAppVersion == ""
  #error "Missing GUI version resource. Build release first, or pass /DMyAppVersion."
#endif
#ifndef MyAppFileVersion
  #define MyAppFileVersion GetVersionNumbersString(BinaryDir + "\drcom-campus.exe")
#endif
#ifndef OutputPath
  #define OutputPath SourcePath + "dist"
#endif
#ifndef OutputName
  #define OutputName "drcom-campus-windows-x86_64-v" + MyAppVersion + "-setup"
#endif
#define MyAppName "DrCom 校园网助手 (Rust)"
#define MyAppPublisher "ZincGluxx"
#define MyAppExeName "drcom-campus.exe"
#define MyAppCliName "drcom-cli.exe"
#define MyAppDaemonName "drcom-daemon.exe"
#define MyAppId "{{5B7E2C41-8A9D-4F3E-B1C6-2D4E7A8F0C93}"

[Setup]
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
OutputDir={#OutputPath}
OutputBaseFilename={#OutputName}
LicenseFile={#PackageDir}\LICENSE
AppPublisherURL=https://github.com/ZincGluxx/drcom-rs
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
; 安装包图标。与 exe 内嵌的图标同源：都取自 C# 版的
; DrComCampus\Resources\icon.ico，副本放在 crates\drcom-gui\assets\ 下。
; 快捷方式不写 IconFilename，直接用 exe 内嵌图标。
SetupIconFile={#SourcePath}crates\drcom-gui\assets\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=no
RestartApplications=no
VersionInfoDescription={#MyAppName}
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}
; Inno 不会从 AppVersion 推导文件版本，缺了这一项时 Setup.exe 的「文件版本」
; 是空的、资源区里是 0.0.0.0 —— 只有产品版本有值，属性页看起来像坏掉的构建。
VersionInfoVersion={#MyAppFileVersion}

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式(&D)"; GroupDescription: "附加选项："

[Files]
Source: "{#BinaryDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryDir}\{#MyAppCliName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinaryDir}\{#MyAppDaemonName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\drcom.ini.example"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\THIRD-PARTY-NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
; Optional for direct local ISCC; generated staging metadata is always present in CI.
Source: "{#PackageDir}\BUILD-INFO.json"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#PackageDir}\RELEASE-NOTES.txt"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\卸载 {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "立即运行 {#MyAppName}"; Flags: nowait skipifsilent postinstall

[UninstallDelete]
; 只清理装在 {app} 里的旧日志：0.1.0 及更早版本把日志写在程序目录，0.1.1 起
; 改到 %LOCALAPPDATA%\DrComCampusRust（drcom.log 与 preferences.dat）。
; 那个目录**故意不删**：preferences.dat 是 DPAPI 加密的账号密码，卸载程序
; 悄悄删掉用户凭据造成的意外，比留下一个几十 KB 的目录严重得多。
Type: files; Name: "{app}\*.log"

[Code]
function OpenQuitEvent(Access: Cardinal; Inherit: Boolean; Name: String): THandle;
  external 'OpenEventW@kernel32.dll stdcall';
function SignalQuitEvent(Handle: THandle): Boolean;
  external 'SetEvent@kernel32.dll stdcall';
function ReleaseHandle(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

// Use the installed process's own shutdown path. Never run an executable
// from a user-selected folder with the elevated installer's privileges.
function RunningInDestination(RequestQuit: Boolean): Boolean;
var
  Locator, Wmi, Processes, Item: Variant;
  Path: String;
  I: Integer;
  Event: THandle;
begin
  Result := False;
  Locator := CreateOleObject('WbemScripting.SWbemLocator');
  Wmi := Locator.ConnectServer('.', 'root\CIMV2');
  Processes := Wmi.ExecQuery('SELECT ProcessId, ExecutablePath FROM Win32_Process WHERE ' +
    'Name="{#MyAppExeName}" OR Name="{#MyAppCliName}" OR Name="{#MyAppDaemonName}"');
  for I := 0 to Processes.Count - 1 do begin
    Item := Processes.ItemIndex(I);
    if not VarIsNull(Item.ExecutablePath) then begin
      Path := Item.ExecutablePath;
      if CompareText(ExtractFileDir(Path), ExpandConstant('{app}')) = 0 then begin
        Result := True;
        if RequestQuit and (CompareText(ExtractFileName(Path), '{#MyAppExeName}') = 0) then begin
          Event := OpenQuitEvent(2, False, 'Local\DrComCampus-Rust-Quit-' + IntToStr(Item.ProcessId));
          if Event <> 0 then begin
            SignalQuitEvent(Event);
            ReleaseHandle(Event);
          end;
        end;
      end;
    end;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  I: Integer;
begin
  Result := '';
  try
    if not RunningInDestination(True) then Exit;
    for I := 1 to 20 do begin
      Sleep(500);
      if not RunningInDestination(False) then Exit;
    end;
    Result := '请先从托盘正常退出此目录中的旧版客户端，并关闭其 CLI 和后台服务，然后重试。';
  except
    Result := '无法确认旧版客户端是否已退出，请检查系统 WMI 服务并重试。';
  end;
end;
