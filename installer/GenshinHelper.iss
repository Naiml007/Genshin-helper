; Genshin Helper Off-Store Public Installer (Inno Setup 6)
#if VER < EncodeVer(6, 7, 0)
  #error "Inno Setup 6.7+ required for RedirectionGuard"
#endif
#define MyAppName "Genshin Helper"
#define MyAppVersion "5.17.0"
#define MyAppPublisher "Genshin-Helper Contributors"
#define MyAppExeName "GenshinHelper.exe"
#define MyHostExeName "GenshinHelperHost.exe"
#define FixedExtensionId "nfkijdoblmphmdljfogooajhbldkeojh"
#define FixedGeckoId "genshin-helper@tuanminh26596.github.io"
#define NativeHostName "com.genshinhelper.host"
#define ElevatedTaskName "GenshinHelper_Elevated"

[Setup]
AppId={{8F6B7A43-4D7E-4C19-9A2B-1E4500B45000}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
UsePreviousAppDir=yes
UsePreviousGroup=yes
UsePreviousTasks=yes
AllowNoIcons=yes
OutputDir=..\dist\installer
OutputBaseFilename=GenshinHelper-Setup-v{#MyAppVersion}
SetupIconFile=..\assets\icons\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
VersionInfoVersion={#MyAppVersion}.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Setup
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}
VersionInfoCopyright=Copyright (c) {#MyAppPublisher} (MIT License)
Compression=lzma2/normal
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no
RedirectionGuard=yes
ShowLanguageDialog=yes

[Languages]
Name: "vietnamese"; MessagesFile: "compiler:Default.isl,Vietnamese.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl,ChineseSimplified.isl"

[CustomMessages]
vietnamese.TaskGroup=Tùy chọn bổ sung:
vietnamese.TaskDesktopIcon=Tạo lối tắt trên màn hình Desktop
vietnamese.TaskAutoStart=Tự chạy nền trong khay hệ thống khi mở Windows
vietnamese.IconGuide=Hướng dẫn cài đặt Extension trình duyệt
vietnamese.IconUninstall=Gỡ cài đặt {#MyAppName}
vietnamese.RunLaunchTray=Khởi động {#MyAppName} trong khay hệ thống ngay bây giờ
vietnamese.RunOpenGuide=Mở hướng dẫn Extension trên trình duyệt (Chrome / Edge / Brave / Firefox)

english.TaskGroup=Additional options:
english.TaskDesktopIcon=Create a Desktop shortcut
english.TaskAutoStart=Launch quietly in System Tray on Windows logon
english.IconGuide=Browser Extension Setup Guide
english.IconUninstall=Uninstall {#MyAppName}
english.RunLaunchTray=Launch {#MyAppName} in System Tray now
english.RunOpenGuide=Open Browser Extension setup guide (Chrome / Edge / Brave / Firefox)

japanese.TaskGroup=追加オプション:
japanese.TaskDesktopIcon=デスクトップにショートカットを作成する
japanese.TaskAutoStart=Windows起動時にタスクトレイで静かに自動起動する
japanese.IconGuide=ブラウザ拡張機能セットアップガイド
japanese.IconUninstall={#MyAppName} をアンインストール
japanese.RunLaunchTray=今すぐタスクトレイで {#MyAppName} を起動する
japanese.RunOpenGuide=ブラウザ拡張機能セットアップガイドを開く (Chrome / Edge / Brave / Firefox)

russian.TaskGroup=Дополнительные параметры:
russian.TaskDesktopIcon=Создать значок на рабочем столе
russian.TaskAutoStart=Тихий автозапуск в системном трее при входе в Windows
russian.IconGuide=Руководство по настройке расширения
russian.IconUninstall=Удалить {#MyAppName}
russian.RunLaunchTray=Запустить {#MyAppName} в трее сейчас
russian.RunOpenGuide=Открыть руководство по расширению браузера (Chrome / Edge / Brave / Firefox)

chinesesimplified.TaskGroup=附加选项：
chinesesimplified.TaskDesktopIcon=创建桌面快捷方式
chinesesimplified.TaskAutoStart=登录 Windows 时在系统托盘静默启动
chinesesimplified.IconGuide=浏览器扩展安装指南
chinesesimplified.IconUninstall=卸载 {#MyAppName}
chinesesimplified.RunLaunchTray=立即在系统托盘启动 {#MyAppName}
chinesesimplified.RunOpenGuide=打开浏览器扩展安装指南 (Chrome / Edge / Brave / Firefox)

[Tasks]
Name: "desktopicon"; Description: "{cm:TaskDesktopIcon}"; GroupDescription: "{cm:TaskGroup}"
Name: "autostart"; Description: "{cm:TaskAutoStart}"; GroupDescription: "{cm:TaskGroup}"

[Files]
Source: "..\dist\GenshinHelper\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "install_extension.html"; DestDir: "{app}"; Flags: ignoreversion
Source: "native_host_manifest.json"; DestDir: "{app}"; DestName: "{#NativeHostName}.json"; Flags: ignoreversion
Source: "native_host_manifest.firefox.json"; DestDir: "{app}"; DestName: "{#NativeHostName}.firefox.json"; Flags: ignoreversion

[InstallDelete]
Type: filesandordirs; Name: "{app}\_internal"
Type: files; Name: "{app}\config.json"

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"
Name: "{group}\{cm:IconGuide}"; Filename: "{app}\install_extension.html"
Name: "{group}\{cm:IconUninstall}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; Native Messaging Host manifest pointers for Chrome, Edge, Brave, Cốc Cốc, Chromium, Vivaldi, and Firefox (HKLM + HKLM32 + HKCU)
Root: HKLM; Subkey: "Software\Google\Chrome\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\Google\Chrome\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Google\Chrome\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Microsoft\Edge\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\Microsoft\Edge\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Microsoft\Edge\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\CocCoc\Browser\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\CocCoc\Browser\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\CocCoc\Browser\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Chromium\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\Chromium\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Chromium\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Vivaldi\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\Vivaldi\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Vivaldi\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.json"; Flags: uninsdeletekey
Root: HKLM; Subkey: "Software\Mozilla\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.firefox.json"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\Mozilla\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.firefox.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Mozilla\NativeMessagingHosts\{#NativeHostName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#NativeHostName}.firefox.json"; Flags: uninsdeletekey

[Run]
; Post-install actions on Finish page (interactive installs)
Filename: "{sys}\schtasks.exe"; Parameters: "/run /tn ""{#ElevatedTaskName}"""; Description: "{cm:RunLaunchTray}"; Flags: runhidden nowait postinstall skipifsilent; Check: IsElevatedTaskAvailable
Filename: "{app}\{#MyAppExeName}"; Parameters: "--minimized"; Description: "{cm:RunLaunchTray}"; Flags: nowait postinstall skipifsilent; Check: ShouldFallbackLaunchInteractiveElevated
Filename: "{app}\{#MyAppExeName}"; Parameters: "--minimized --no-elevate"; Description: "{cm:RunLaunchTray}"; Flags: nowait postinstall skipifsilent runasoriginaluser; Check: ShouldFallbackLaunchInteractiveUser
Filename: "{app}\install_extension.html"; Description: "{cm:RunOpenGuide}"; Flags: shellexec postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/f /im {#MyAppExeName}"; Flags: runhidden; RunOnceId: "KillMainApp"
Filename: "{sys}\taskkill.exe"; Parameters: "/f /im {#MyHostExeName}"; Flags: runhidden; RunOnceId: "KillHostApp"
Filename: "{sys}\schtasks.exe"; Parameters: "/delete /f /tn ""{#ElevatedTaskName}"""; Flags: runhidden; RunOnceId: "DeleteElevTask"

[UninstallDelete]
Type: files; Name: "{app}\extension_path.js"

[Code]
type
  TFileDispositionInfo = record
    DeleteFile: Byte;
  end;
  TFileBasicInfo = record
    CreationTimeLo: Cardinal;
    CreationTimeHi: Cardinal;
    LastAccessTimeLo: Cardinal;
    LastAccessTimeHi: Cardinal;
    LastWriteTimeLo: Cardinal;
    LastWriteTimeHi: Cardinal;
    ChangeTimeLo: Cardinal;
    ChangeTimeHi: Cardinal;
    FileAttributes: Cardinal;
    Padding: Cardinal;
  end;
  TByHandleFileInfo = record
    dwFileAttributes: Cardinal;
    ftCreationTimeLo: Cardinal;
    ftCreationTimeHi: Cardinal;
    ftLastAccessTimeLo: Cardinal;
    ftLastAccessTimeHi: Cardinal;
    ftLastWriteTimeLo: Cardinal;
    ftLastWriteTimeHi: Cardinal;
    dwVolumeSerialNumber: Cardinal;
    nFileSizeHigh: Cardinal;
    nFileSizeLow: Cardinal;
    nNumberOfLinks: Cardinal;
    nFileIndexHigh: Cardinal;
    nFileIndexLow: Cardinal;
  end;

function PostMessageW(hWnd: HWND; Msg: Cardinal; wParam, lParam: LongInt): Integer;
  external 'PostMessageW@user32.dll stdcall';
function GetFileAttributesW(lpFileName: string): Cardinal;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function CreateFileW(lpFileName: string; dwDesiredAccess, dwShareMode: Cardinal; lpSecurityAttributes: THandle; dwCreationDisposition, dwFlagsAndAttributes: Cardinal; hTemplateFile: THandle): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function CloseHandle(hObject: THandle): Integer;
  external 'CloseHandle@kernel32.dll stdcall';
function GetFileInformationByHandle(hFile: THandle; var lpFileInformation: TByHandleFileInfo): Integer;
  external 'GetFileInformationByHandle@kernel32.dll stdcall';
function SetFileDispositionByHandle(hFile: THandle; FileInformationClass: Cardinal; var lpFileInformation: TFileDispositionInfo; dwBufferSize: Cardinal): Integer;
  external 'SetFileInformationByHandle@kernel32.dll stdcall';
function SetFileBasicInfoByHandle(hFile: THandle; FileInformationClass: Cardinal; var lpFileInformation: TFileBasicInfo; dwBufferSize: Cardinal): Integer;
  external 'SetFileInformationByHandle@kernel32.dll stdcall';
function SetProcessMitigationPolicy(MitigationPolicy: Cardinal; var lpBuffer: Cardinal; dwLength: Cardinal): Integer;
  external 'SetProcessMitigationPolicy@kernel32.dll stdcall delayload';

var
  GExistingInstall: Boolean;
  GPrevVersion: string;
  GPrevInstallDir: string;
  ModePage: TInputOptionWizardPage;
  GPurgeUserData: Boolean;
  GExtUninstallSignaled: Boolean;
  GInstallDirLocked: Boolean;
  GTaskRegistered: Boolean;

function GetUILang(): string;
var
  Lang: string;
  LangId: Integer;
begin
  Lang := Lowercase(ActiveLanguage());
  if Lang = 'vietnamese' then
    Result := 'vi'
  else if Lang = 'japanese' then
    Result := 'ja'
  else if Lang = 'russian' then
    Result := 'ru'
  else if Lang = 'chinesesimplified' then
    Result := 'zh-hans'
  else if Lang <> '' then
    Result := 'en'
  else
  begin
    LangId := GetUILanguage and $03FF;
    if LangId = $2A then
      Result := 'vi'
    else if LangId = $11 then
      Result := 'ja'
    else if LangId = $19 then
      Result := 'ru'
    else if (LangId = $04) and ((GetUILanguage = $0804) or (GetUILanguage = $1004)) then
      Result := 'zh-hans'
    else
      Result := 'en';
  end;
end;

function IsSafeLocalInstallDir(const Dir: string): Boolean;
var
  D: string;
begin
  D := RemoveBackslashUnlessRoot(Trim(Dir));
  Result := False;
  if Length(D) <= 3 then
    Exit;
  if not (((D[1] >= 'A') and (D[1] <= 'Z')) or ((D[1] >= 'a') and (D[1] <= 'z'))) then
    Exit;
  if (D[2] <> ':') or (D[3] <> '\') then
    Exit;
  if Pos('..', D) > 0 then
    Exit;
  if Pos('\\', Copy(D, 3, Length(D))) > 0 then
    Exit;
  Result := True;
end;

function HasReparseInPath(const Dir: string): Boolean;
var
  Clean, Prefix: string;
  I: Integer;
  Attrs: Cardinal;
begin
  Result := False;
  Clean := RemoveBackslashUnlessRoot(Trim(Dir));
  if Length(Clean) < 3 then
    Exit;
  I := 4;
  while I <= Length(Clean) + 1 do
  begin
    if (I > Length(Clean)) or (Clean[I] = '\') then
    begin
      Prefix := Copy(Clean, 1, I - 1);
      Attrs := GetFileAttributesW(Prefix);
      if (Attrs <> $FFFFFFFF) and ((Attrs and $0400) <> 0) then
      begin
        Result := True;
        Exit;
      end;
    end;
    I := I + 1;
  end;
end;

function UnsafeInstallDirMessage(const Dir: string): string;
begin
  if GetUILang() = 'vi' then
    Result :=
      'Thư mục cài đặt không an toàn hoặc chứa symlink / junction (reparse point):' + #13#10 +
      Dir + #13#10 + #13#10 +
      'Hãy chọn một thư mục cục bộ tiêu chuẩn (ví dụ: C:\Program Files\Genshin Helper).'
  else if GetUILang() = 'ja' then
    Result :=
      'インストール先フォルダが安全でないか、シンボリックリンク / ジャンクションが含まれています:' + #13#10 +
      Dir + #13#10 + #13#10 +
      '標準のローカルフォルダ (例: C:\Program Files\Genshin Helper) を選択してください。'
  else if GetUILang() = 'ru' then
    Result :=
      'Папка установки небезопасна или содержит символическую ссылку / точку соединения (junction):' + #13#10 +
      Dir + #13#10 + #13#10 +
      'Выберите стандартную локальную папку (например: C:\Program Files\Genshin Helper).'
  else if GetUILang() = 'zh-hans' then
    Result :=
      '安装文件夹不安全，或包含符号链接/目录联接 (reparse point)：' + #13#10 +
      Dir + #13#10 + #13#10 +
      '请选择标准的本地文件夹（例如：C:\Program Files\Genshin Helper）。'
  else
    Result :=
      'The destination folder is unsafe or contains a symlink / junction (reparse point):' + #13#10 +
      Dir + #13#10 + #13#10 +
      'Please choose a standard local directory (for example: C:\Program Files\Genshin Helper).';
end;

function LockInstallDirAcls(const AppDir: string): Boolean;
var
  ResetRootParams, LockRootParams, ResetTreeParams: string;
  ResultCode: Integer;
begin
  Result := False;
  if (not IsSafeLocalInstallDir(AppDir)) or HasReparseInPath(AppDir) then
    Exit;
  // Lock install directory ACLs to Administrators (F), SYSTEM (F), Authenticated Users (RX)
  // before registering/launching any elevated scheduled task pointing into {app}.
  // 1) Reset {app} itself to strip any pre-existing explicit ACEs.
  // 2) Lock {app} with protected (OI)(CI) ACEs (NO /T: applying (OI)(CI) with /inheritance:r
  //    recursively strips all ACEs from leaf files, leaving empty DACLs).
  // 3) Reset descendants under {app}\* so files and subdirectories inherit clean (I) ACEs.
  ResetRootParams := '"' + AppDir + '" /reset /L /Q';
  if (not Exec(ExpandConstant('{sys}\icacls.exe'), ResetRootParams, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)) or (ResultCode <> 0) then
    Exit;
  LockRootParams :=
    '"' + AppDir + '" /inheritance:r ' +
    '/grant:r "*S-1-5-32-544:(OI)(CI)F" ' +
    '/grant:r "*S-1-5-18:(OI)(CI)F" ' +
    '/grant:r "*S-1-5-11:(OI)(CI)RX" /L /Q';
  if (not Exec(ExpandConstant('{sys}\icacls.exe'), LockRootParams, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)) or (ResultCode <> 0) then
    Exit;
  ResetTreeParams := '"' + AppDir + '\*" /reset /T /L /Q';
  if Exec(ExpandConstant('{sys}\icacls.exe'), ResetTreeParams, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    Result := (ResultCode = 0);
end;

function IsInstallDirAdminProtected(): Boolean;
var
  AppDir: string;
begin
  if GInstallDirLocked then
  begin
    Result := True;
    Exit;
  end;
  AppDir := RemoveBackslashUnlessRoot(Trim(ExpandConstant('{app}')));
  if LockInstallDirAcls(AppDir) then
  begin
    GInstallDirLocked := True;
    Result := True;
  end
  else
    Result := False;
end;

function IsElevatedTaskAvailable(): Boolean;
begin
  Result := GInstallDirLocked and GTaskRegistered;
end;

function ShouldFallbackLaunchInteractiveElevated(): Boolean;
begin
  Result := GInstallDirLocked and (not GTaskRegistered);
end;

function ShouldFallbackLaunchInteractiveUser(): Boolean;
begin
  Result := not GInstallDirLocked;
end;

function ShouldRelaunchAfterSilentUpdate(): Boolean;
begin
  Result :=
    WizardSilent() and
    (Lowercase(ExpandConstant('{param:AUTOUPDATE|1}')) <> 'exit');
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  ChosenDir: string;
begin
  Result := True;
  if CurPageID = wpSelectDir then
  begin
    ChosenDir := RemoveBackslashUnlessRoot(Trim(WizardDirValue()));
    if (not IsSafeLocalInstallDir(ChosenDir)) or HasReparseInPath(ChosenDir) then
    begin
      MsgBox(UnsafeInstallDirMessage(ChosenDir), mbError, MB_OK);
      Result := False;
    end;
  end;
end;

function SanitizeSemVer(const S: string): string;
var
  I, MaxLen: Integer;
  Ch: Char;
begin
  Result := '';
  MaxLen := Length(S);
  if MaxLen > 32 then
    MaxLen := 32;
  for I := 1 to MaxLen do
  begin
    Ch := S[I];
    if ((Ch >= '0') and (Ch <= '9')) or
       ((Ch >= 'A') and (Ch <= 'Z')) or
       ((Ch >= 'a') and (Ch <= 'z')) or
       (Ch = '.') or (Ch = '-') or (Ch = '+') then
      Result := Result + Ch;
  end;
end;

procedure DetectExistingInstall();
var
  UninstKey, Ver, Dir, DefaultDir: string;
begin
  GExistingInstall := False;
  GPrevVersion := '';
  GPrevInstallDir := '';
  UninstKey := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{8F6B7A43-4D7E-4C19-9A2B-1E4500B45000}_is1';

  // Security (#32): only trust HKLM Uninstall entries (matches PrivilegesRequired=admin)
  if RegQueryStringValue(HKLM, UninstKey, 'DisplayVersion', Ver) then
  begin
    GExistingInstall := True;
    GPrevVersion := SanitizeSemVer(Trim(Ver));
  end;

  if RegQueryStringValue(HKLM, UninstKey, 'InstallLocation', Dir) then
  begin
    Dir := RemoveBackslashUnlessRoot(Trim(Dir));
    if IsSafeLocalInstallDir(Dir) then
    begin
      GPrevInstallDir := Dir;
      GExistingInstall := True;
    end;
  end;

  if not GExistingInstall then
  begin
    DefaultDir := ExpandConstant('{autopf}\{#MyAppName}');
    if FileExists(DefaultDir + '\{#MyAppExeName}') then
    begin
      GExistingInstall := True;
      GPrevInstallDir := DefaultDir;
    end;
  end;
end;

function IsQuickUpdateSelected(): Boolean;
begin
  Result := GExistingInstall and (ModePage <> nil) and (ModePage.SelectedValueIndex = 0);
end;

procedure InitializeWizard();
var
  PageTitle, PageSub, PageDesc, OptUpdate, OptCustom: string;
begin
  DetectExistingInstall();
  if not GExistingInstall then
    Exit;

  if GetUILang() = 'vi' then
  begin
    WizardForm.WelcomeLabel1.Caption := 'Cập nhật {#MyAppName} {#MyAppVersion}';
    PageTitle := 'Phát hiện bản {#MyAppName} đã cài sẵn';
    if (GPrevVersion <> '') and (GPrevVersion <> '{#MyAppVersion}') then
    begin
      PageSub := 'Phiên bản hiện tại: v' + GPrevVersion + ' → Phiên bản mới: v{#MyAppVersion}';
      OptUpdate := 'Cập nhật {#MyAppName} (v' + GPrevVersion + ' → v{#MyAppVersion}) — giữ nguyên thư mục & cài đặt cũ';
    end
    else
    begin
      PageSub := 'Phiên bản v{#MyAppVersion} đã có sẵn trên máy này';
      OptUpdate := 'Cập nhật / Cài đè {#MyAppName} v{#MyAppVersion} — giữ nguyên thư mục & cài đặt cũ';
    end;
    PageDesc := 'Chọn Cập nhật để nâng cấp nhanh không mất phím tắt, cấu hình HUD hay dữ liệu bản đồ. Sau khi xong, chỉ cần bấm Tải lại (↻) trên Extension trình duyệt.';
    OptCustom := 'Cài đặt tùy chỉnh (chọn lại thư mục cài đặt và tùy chọn khởi động)';
  end
  else if GetUILang() = 'ja' then
  begin
    WizardForm.WelcomeLabel1.Caption := '{#MyAppName} {#MyAppVersion} の更新';
    PageTitle := '既存の {#MyAppName} インストールを検出しました';
    if (GPrevVersion <> '') and (GPrevVersion <> '{#MyAppVersion}') then
    begin
      PageSub := '現在: v' + GPrevVersion + ' → 新バージョン: v{#MyAppVersion}';
      OptUpdate := '{#MyAppName} を更新 (v' + GPrevVersion + ' → v{#MyAppVersion}) — 既存フォルダと設定を保持';
    end
    else
    begin
      PageSub := 'v{#MyAppVersion} はすでにこのPCにインストールされています';
      OptUpdate := '{#MyAppName} v{#MyAppVersion} を上書き更新 — 既存フォルダと設定を保持';
    end;
    PageDesc := '「更新」を選ぶとホットキー・HUD配置・マップデータを維持したままアップグレードできます。完了後はブラウザ拡張機能で「再読み込み (↻)」を押すだけです。';
    OptCustom := 'カスタムインストール (インストール先フォルダや起動タスクを再選択)';
  end
  else if GetUILang() = 'ru' then
  begin
    WizardForm.WelcomeLabel1.Caption := 'Обновление {#MyAppName} {#MyAppVersion}';
    PageTitle := 'Обнаружена установленная версия {#MyAppName}';
    if (GPrevVersion <> '') and (GPrevVersion <> '{#MyAppVersion}') then
    begin
      PageSub := 'Установлено: v' + GPrevVersion + ' → Новая версия: v{#MyAppVersion}';
      OptUpdate := 'Обновить {#MyAppName} (v' + GPrevVersion + ' → v{#MyAppVersion}) — сохранить папку и настройки';
    end
    else
    begin
      PageSub := 'Версия v{#MyAppVersion} уже установлена на этом ПК';
      OptUpdate := 'Обновить / Переустановить {#MyAppName} v{#MyAppVersion} — сохранить папку и настройки';
    end;
    PageDesc := 'Выберите «Обновить» для быстрого обновления с сохранением клавиш, расположения HUD и базы карт. После завершения нажмите Обновить (↻) в расширении браузера.';
    OptCustom := 'Выборочная установка (выбрать папку установки и задачи запуска)';
  end
  else if GetUILang() = 'zh-hans' then
  begin
    WizardForm.WelcomeLabel1.Caption := '更新 {#MyAppName} {#MyAppVersion}';
    PageTitle := '检测到已安装的 {#MyAppName}';
    if (GPrevVersion <> '') and (GPrevVersion <> '{#MyAppVersion}') then
    begin
      PageSub := '当前版本：v' + GPrevVersion + ' → 新版本：v{#MyAppVersion}';
      OptUpdate := '更新 {#MyAppName} (v' + GPrevVersion + ' → v{#MyAppVersion}) — 保留现有文件夹和设置';
    end
    else
    begin
      PageSub := '此电脑已安装 v{#MyAppVersion}';
      OptUpdate := '更新/重新安装 {#MyAppName} v{#MyAppVersion} — 保留现有文件夹和设置';
    end;
    PageDesc := '选择「更新」可原地升级，并保留热键、HUD 布局和地图数据。完成后，只需在浏览器扩展上点击重新加载 (↻)。';
    OptCustom := '自定义安装（选择安装文件夹和启动任务）';
  end
  else
  begin
    WizardForm.WelcomeLabel1.Caption := 'Update {#MyAppName} {#MyAppVersion}';
    PageTitle := 'Existing {#MyAppName} Installation Detected';
    if (GPrevVersion <> '') and (GPrevVersion <> '{#MyAppVersion}') then
    begin
      PageSub := 'Installed: v' + GPrevVersion + ' -> New version: v{#MyAppVersion}';
      OptUpdate := 'Update {#MyAppName} (v' + GPrevVersion + ' -> v{#MyAppVersion}) — keep existing folder & settings';
    end
    else
    begin
      PageSub := 'Version {#MyAppVersion} is already installed on this PC';
      OptUpdate := 'Update / Reinstall {#MyAppName} v{#MyAppVersion} — keep existing folder & settings';
    end;
    PageDesc := 'Choose Update to upgrade in place while keeping your hotkeys, HUD layout, and map datasets. Afterward, simply click Reload (↻) on the browser extension.';
    OptCustom := 'Custom install (choose destination folder and startup tasks)';
  end;

  ModePage := CreateInputOptionPage(wpWelcome, PageTitle, PageSub, PageDesc, True, False);
  ModePage.Add(OptUpdate);
  ModePage.Add(OptCustom);
  ModePage.SelectedValueIndex := 0;
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := False;
  if IsQuickUpdateSelected() then
  begin
    if (PageID = wpSelectDir) or (PageID = wpSelectProgramGroup) or (PageID = wpSelectTasks) then
      Result := True;
  end;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpReady) and IsQuickUpdateSelected() then
  begin
    if (GPrevInstallDir <> '') and (WizardForm.DirEdit.Text <> GPrevInstallDir) then
      WizardForm.DirEdit.Text := GPrevInstallDir;
    if GetUILang() = 'vi' then
      WizardForm.NextButton.Caption := '&Cập nhật'
    else if GetUILang() = 'ja' then
      WizardForm.NextButton.Caption := '更新(&U)'
    else if GetUILang() = 'ru' then
      WizardForm.NextButton.Caption := '&Обновить'
    else if GetUILang() = 'zh-hans' then
      WizardForm.NextButton.Caption := '更新(&U)'
    else
      WizardForm.NextButton.Caption := '&Update';
  end
  else if (CurPageID = wpFinished) and GExistingInstall then
  begin
    if GetUILang() = 'vi' then
      WizardForm.FinishedLabel.Caption :=
        'Đã cập nhật {#MyAppName} lên phiên bản {#MyAppVersion} thành công!' + #13#10 + #13#10 +
        'Giữ tích trang hướng dẫn trình duyệt bên dưới để xem bước Tải lại (↻) Extension (mất ~5 giây, không cần Load unpacked lại).'
    else if GetUILang() = 'ja' then
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} をバージョン {#MyAppVersion} へ正常に更新しました！' + #13#10 + #13#10 +
        '下の「ブラウザ拡張機能セットアップガイドを開く」にチェックを入れたままにすると、拡張機能の再読み込み (↻) 手順を確認できます (約5秒、フォルダ再指定は不要)。'
    else if GetUILang() = 'ru' then
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} успешно обновлён до версии {#MyAppVersion}!' + #13#10 + #13#10 +
        'Оставьте отметку «Открыть руководство по расширению браузера» ниже для шага обновления расширения (↻) в 1 клик (~5 секунд, заново выбирать папку не нужно).'
    else if GetUILang() = 'zh-hans' then
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} 已更新到版本 {#MyAppVersion}！' + #13#10 + #13#10 +
        '保持勾选下方的「打开浏览器扩展安装指南」，按步骤点击一次重新加载 (↻) 扩展（约 5 秒，无需再次选择文件夹）。'
    else
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} has been updated to version {#MyAppVersion}!' + #13#10 + #13#10 +
        'Keep the Browser Extension guide checked below for the 1-click Extension Reload (↻) step (~5 seconds, no need to Load unpacked again).';
  end
  else if (CurPageID = wpFinished) and (not GExistingInstall) then
  begin
    if GetUILang() = 'vi' then
      WizardForm.FinishedLabel.Caption :=
        'Đã cài đặt {#MyAppName} {#MyAppVersion} lên máy tính thành công!' + #13#10 + #13#10 +
        'Chỉ còn 1 bước cuối (~20 giây): giữ nguyên dấu tích "Mở hướng dẫn Extension" bên dưới để nạp thư mục "extension" vào Chrome / Edge / Brave / Firefox.' + #13#10 +
        '(Có thể mở lại trang này bất kỳ lúc nào qua Start Menu → Genshin Helper → Hướng dẫn cài đặt Extension trình duyệt.)'
    else if GetUILang() = 'ja' then
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} {#MyAppVersion} をPCにインストールしました！' + #13#10 + #13#10 +
        '残り1ステップです (約20秒): 下の「ブラウザ拡張機能セットアップガイドを開く」にチェックを入れたまま完了し、"extension" フォルダを Chrome / Edge / Brave / Firefox に読み込んでください。' + #13#10 +
        '(このガイドは スタートメニュー → Genshin Helper → ブラウザ拡張機能セットアップガイド からいつでも再表示できます。)'
    else if GetUILang() = 'ru' then
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} {#MyAppVersion} установлен на ваш ПК!' + #13#10 + #13#10 +
        'Остался последний шаг (~20 секунд): оставьте галочку «Открыть руководство по расширению браузера» ниже, чтобы загрузить папку «extension» в Chrome / Edge / Brave / Firefox.' + #13#10 +
        '(Руководство всегда можно открыть через Пуск → Genshin Helper → Руководство по настройке расширения.)'
    else if GetUILang() = 'zh-hans' then
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} {#MyAppVersion} 已安装到你的电脑！' + #13#10 + #13#10 +
        '只剩最后一步（约 20 秒）：保持勾选下方的「打开浏览器扩展安装指南」，将 "extension" 文件夹加载到 Chrome / Edge / Brave / Firefox。' + #13#10 +
        '（可随时从 开始菜单 → Genshin Helper → 浏览器扩展安装指南 重新打开。）'
    else
      WizardForm.FinishedLabel.Caption :=
        '{#MyAppName} {#MyAppVersion} has been installed on your PC!' + #13#10 + #13#10 +
        'One final step remains (~20 seconds): keep "Open Browser Extension setup guide" checked below to load the "extension" folder into Chrome / Edge / Brave / Firefox.' + #13#10 +
        '(You can reopen this guide anytime from Start Menu → Genshin Helper → Browser Extension Setup Guide.)';
  end;
end;

function IsExeRunningWmi(const ExeName: string): Boolean;
var
  FSWbemLocator, FWMIService, FWbemObjectSet: Variant;
begin
  Result := False;
  try
    FSWbemLocator := CreateOleObject('WbemScripting.SWbemLocator');
    FWMIService := FSWbemLocator.ConnectServer('', 'root\CIMV2', '', '');
    FWbemObjectSet := FWMIService.ExecQuery(
      'SELECT ProcessId FROM Win32_Process WHERE Name = ''' + ExeName + ''''
    );
    Result := (FWbemObjectSet.Count > 0);
  except
    Result := False;
  end;
end;

function IsMainAppRunning(): Boolean;
begin
  if (FindWindowByWindowName('GenshinHelperTray') <> 0) or
     CheckForMutexes('Local\GenshinHelper_SingleInstance_v4') then
  begin
    Result := True;
    Exit;
  end;
  Result := IsExeRunningWmi('{#MyAppExeName}');
end;

function IsAnyAppProcessRunning(): Boolean;
begin
  Result := IsMainAppRunning() or IsExeRunningWmi('{#MyHostExeName}');
end;

function HasUninstallSwitch(const SwitchName: string): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), SwitchName) = 0 then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function TryGracefulHttpShutdown(const RequestExtUninstall: Boolean): Boolean;
var
  HttpReq: Variant;
  TrayHwnd: HWND;
  Payload: string;
begin
  Result := False;
  if RequestExtUninstall then
    Payload := '{"uninstall_extension":true,"skip_exit_update":true}'
  else
    Payload := '{"skip_exit_update":true}';
  try
    HttpReq := CreateOleObject('WinHttp.WinHttpRequest.5.1');
    HttpReq.SetTimeouts(400, 400, 800, 1200);
    // WinHttpRequestOption_EnableRedirects = 6: never follow HTTP redirects during shutdown
    HttpReq.Option(6) := False;
    HttpReq.Open('POST', 'http://127.0.0.1:8765/shutdown', False);
    HttpReq.SetRequestHeader('Content-Type', 'application/json');
    HttpReq.Send(Payload);
    Result := (HttpReq.Status = 200);
  except
    Result := False;
  end;

  if RequestExtUninstall and Result then
    Sleep(240);

  TrayHwnd := FindWindowByWindowName('GenshinHelperTray');
  if TrayHwnd <> 0 then
    PostMessageW(TrayHwnd, $0010, 0, 0);
end;

function StopRunningAppProcesses(const RequestExtUninstall: Boolean): Boolean;
var
  I, ResultCode: Integer;
begin
  if TryGracefulHttpShutdown(RequestExtUninstall) and RequestExtUninstall then
    GExtUninstallSignaled := True;
  for I := 1 to 12 do
  begin
    if not IsAnyAppProcessRunning() then
    begin
      Result := True;
      Exit;
    end;
    Sleep(200);
  end;

  if IsMainAppRunning() then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/f /im {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
  if IsAnyAppProcessRunning() then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/f /im {#MyHostExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;

  for I := 1 to 12 do
  begin
    if not IsAnyAppProcessRunning() then
    begin
      Result := True;
      Exit;
    end;
    Sleep(200);
  end;

  if IsAnyAppProcessRunning() then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/f /im {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/f /im {#MyHostExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    for I := 1 to 5 do
    begin
      if not IsAnyAppProcessRunning() then
      begin
        Result := True;
        Exit;
      end;
      Sleep(200);
    end;
  end;

  Result := not IsAnyAppProcessRunning();
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  AppDir, PromptMsg, AbortMsg, RetryMsg, SilentFailMsg: string;
begin
  Result := '';
  GInstallDirLocked := False;
  GTaskRegistered := False;
  AppDir := RemoveBackslashUnlessRoot(Trim(ExpandConstant('{app}')));
  if (not IsSafeLocalInstallDir(AppDir)) or HasReparseInPath(AppDir) then
  begin
    Result := UnsafeInstallDirMessage(AppDir);
    Exit;
  end;
  if GetUILang() = 'vi' then
  begin
    PromptMsg :=
      '{#MyAppName} đang chạy nền (hoặc trong khay hệ thống).' + #13#10 + #13#10 +
      'Bạn có muốn tự động đóng ứng dụng để tiếp tục cài đặt phiên bản {#MyAppVersion} không?';
    AbortMsg := 'Đã hủy cài đặt vì {#MyAppName} vẫn đang chạy. Hãy thoát ứng dụng rồi chạy lại bộ cài.';
    RetryMsg := 'Không thể tự đóng hoàn toàn {#MyAppName}. Hãy thoát ứng dụng từ khay hệ thống rồi bấm Thử lại.';
    SilentFailMsg := 'Không thể đóng tiến trình {#MyAppName} đang chạy khi cài đặt im lặng.';
  end
  else if GetUILang() = 'ja' then
  begin
    PromptMsg :=
      '{#MyAppName} がバックグラウンド (またはタスクトレイ) で実行中です。' + #13#10 + #13#10 +
      'v{#MyAppVersion} のインストールを続行するため、自動的に終了しますか？';
    AbortMsg := '{#MyAppName} が起動中のためインストールを中止しました。アプリを終了してから再実行してください。';
    RetryMsg := '{#MyAppName} を自動終了できませんでした。タスクトレイから手動で終了し「再試行」を押してください。';
    SilentFailMsg := 'サイレントインストール中に実行中の {#MyAppName} プロセスを終了できませんでした。';
  end
  else if GetUILang() = 'ru' then
  begin
    PromptMsg :=
      '{#MyAppName} сейчас запущен в фоне (или в системном трее).' + #13#10 + #13#10 +
      'Закрыть приложение автоматически для продолжения установки v{#MyAppVersion}?';
    AbortMsg := 'Установка отменена, так как {#MyAppName} всё ещё запущен. Закройте приложение и запустите установщик снова.';
    RetryMsg := 'Не удалось автоматически закрыть {#MyAppName}. Закройте его вручную через системный трей и нажмите «Повтор».';
    SilentFailMsg := 'Не удалось закрыть запущенный процесс {#MyAppName} при тихой установке.';
  end
  else if GetUILang() = 'zh-hans' then
  begin
    PromptMsg :=
      '{#MyAppName} 正在后台（或系统托盘中）运行。' + #13#10 + #13#10 +
      '是否自动关闭应用以继续安装 v{#MyAppVersion}？';
    AbortMsg := '安装已取消，因为 {#MyAppName} 仍在运行。请退出应用后重新运行安装程序。';
    RetryMsg := '无法自动关闭 {#MyAppName}。请从系统托盘手动退出，然后点击「重试」。';
    SilentFailMsg := '静默安装时无法关闭正在运行的 {#MyAppName} 进程。';
  end
  else
  begin
    PromptMsg :=
      '{#MyAppName} is currently running in the background (or system tray).' + #13#10 + #13#10 +
      'Would you like to close it automatically to continue installing v{#MyAppVersion}?';
    AbortMsg := 'Installation cancelled because {#MyAppName} is still running. Please quit the app and re-run Setup.';
    RetryMsg := 'Could not automatically stop {#MyAppName}. Please close it manually from the system tray and click Retry.';
    SilentFailMsg := 'Unable to close running {#MyAppName} process during silent install.';
  end;

  while IsAnyAppProcessRunning() do
  begin
    if WizardSilent() then
    begin
      if not StopRunningAppProcesses(False) then
      begin
        Result := SilentFailMsg;
      end;
      Break;
    end;

    if MsgBox(PromptMsg, mbConfirmation, MB_YESNO) <> IDYES then
    begin
      Result := AbortMsg;
      Exit;
    end;

    if StopRunningAppProcesses(False) then
      Break;

    if MsgBox(RetryMsg, mbError, MB_RETRYCANCEL) <> IDRETRY then
    begin
      Result := AbortMsg;
      Exit;
    end;
  end;
end;

procedure EnableRedirectionTrustMitigation();
var
  Flags: Cardinal;
begin
  // ProcessRedirectionTrustPolicy (16), EnforceRedirectionTrust = 1 ($00000001)
  Flags := $00000001;
  try
    SetProcessMitigationPolicy(16, Flags, 4);
  except
    // Not fatal on pre-Windows 10/11 builds lacking this mitigation policy
  end;
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  EnableRedirectionTrustMitigation();
  GExtUninstallSignaled := False;
  GPurgeUserData := HasUninstallSwitch('/PURGEDATA');
end;

procedure ClearReadOnlyByHandle(const H: THandle; const CurAttrs: Cardinal);
var
  BasicInfo: TFileBasicInfo;
begin
  if (CurAttrs and $0001) = 0 then
    Exit;
  BasicInfo.CreationTimeLo := 0;
  BasicInfo.CreationTimeHi := 0;
  BasicInfo.LastAccessTimeLo := 0;
  BasicInfo.LastAccessTimeHi := 0;
  BasicInfo.LastWriteTimeLo := 0;
  BasicInfo.LastWriteTimeHi := 0;
  BasicInfo.ChangeTimeLo := 0;
  BasicInfo.ChangeTimeHi := 0;
  BasicInfo.FileAttributes := CurAttrs and (not $0001);
  if BasicInfo.FileAttributes = 0 then
    BasicInfo.FileAttributes := $00000080; // FILE_ATTRIBUTE_NORMAL
  BasicInfo.Padding := 0;
  SetFileBasicInfoByHandle(H, 0 {FileBasicInfo}, BasicInfo, 40);
end;

procedure DeleteByHandle(const H: THandle);
var
  DispInfo: TFileDispositionInfo;
begin
  DispInfo.DeleteFile := 1;
  SetFileDispositionByHandle(H, 4 {FileDispositionInfo}, DispInfo, 1);
end;

procedure SafeDeleteTreeNoReparseInternal(const TargetPath: string);
var
  Attrs, AccessMask, ShareMode, FlagsMask: Cardinal;
  H: THandle;
  Info: TByHandleFileInfo;
  FindRec: TFindRec;
  ChildPath: string;
begin
  if Trim(TargetPath) = '' then
    Exit;
  Attrs := GetFileAttributesW(TargetPath);
  if Attrs = $FFFFFFFF then
    Exit;

  // DELETE ($00010000) | FILE_READ_ATTRIBUTES ($0080) | FILE_WRITE_ATTRIBUTES ($0100)
  AccessMask := $00010180;
  // Open leaf files/reparse points exclusively (0); pin real directories against junction swap (READ|WRITE, no DELETE)
  if ((Attrs and $0400) = 0) and ((Attrs and $0010) <> 0) then
    ShareMode := $00000003 // FILE_SHARE_READ | FILE_SHARE_WRITE
  else
    ShareMode := 0;
  // FILE_FLAG_OPEN_REPARSE_POINT ($00200000) | FILE_FLAG_BACKUP_SEMANTICS ($02000000)
  FlagsMask := $02200000;

  H := CreateFileW(TargetPath, AccessMask, ShareMode, 0, 3 {OPEN_EXISTING}, FlagsMask, 0);
  if (H = 0) or (H = THandle(-1)) then
    Exit;

  if GetFileInformationByHandle(H, Info) = 0 then
  begin
    CloseHandle(H);
    Exit;
  end;

  // Verify on the pinned handle itself that this entry is not a reparse point / junction
  if (Info.dwFileAttributes and $0400) <> 0 then
  begin
    DeleteByHandle(H);
    CloseHandle(H);
    Exit;
  end;

  if (Info.dwFileAttributes and $0010) = 0 then
  begin
    ClearReadOnlyByHandle(H, Info.dwFileAttributes);
    DeleteByHandle(H);
    CloseHandle(H);
    Exit;
  end;

  if FindFirst(TargetPath + '\*', FindRec) then
  begin
    try
      repeat
        if (FindRec.Name <> '.') and (FindRec.Name <> '..') then
        begin
          ChildPath := TargetPath + '\' + FindRec.Name;
          SafeDeleteTreeNoReparseInternal(ChildPath);
        end;
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;

  ClearReadOnlyByHandle(H, Info.dwFileAttributes);
  DeleteByHandle(H);
  CloseHandle(H);
end;

procedure SafeDeleteTreeNoReparse(const TargetPath: string);
var
  Clean, ParentDir: string;
begin
  Clean := RemoveBackslashUnlessRoot(Trim(TargetPath));
  if not IsSafeLocalInstallDir(Clean) then
    Exit;
  ParentDir := ExtractFileDir(Clean);
  if (ParentDir <> '') and HasReparseInPath(ParentDir) then
    Exit;
  SafeDeleteTreeNoReparseInternal(Clean);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  PurgeMsg, RoamingDir, LocalDir, DoneMsg: string;
begin
  if CurUninstallStep = usUninstall then
  begin
    if (not UninstallSilent()) and (not GPurgeUserData) then
    begin
      if GetUILang() = 'vi' then
      begin
        PurgeMsg :=
          'Bạn có muốn xóa sạch toàn bộ dữ liệu người dùng không?' + #13#10 + #13#10 +
          '• Cấu hình phím tắt, ngôn ngữ, bố cục HUD & Thư viện tuyến đã lưu (%APPDATA%\GenshinHelper)' + #13#10 +
          '• Cache dữ liệu bản đồ HoYoLAB (~15 MB) & bộ nhớ đệm cập nhật (%LOCALAPPDATA%\GenshinHelper)' + #13#10 +
          '• Mở xác nhận gỡ Browser Extension (nếu trình duyệt đang mở)' + #13#10 + #13#10 +
          'Chọn Không (No) nếu bạn chỉ muốn gỡ ra cài lại và giữ nguyên cài đặt cũ.';
      end
      else if GetUILang() = 'ja' then
      begin
        PurgeMsg :=
          'ユーザーデータもすべて完全に削除しますか？' + #13#10 + #13#10 +
          '• ホットキー・言語設定・HUD配置・保存済みルート (%APPDATA%\GenshinHelper)' + #13#10 +
          '• HoYoLABマップキャッシュ (~15 MB) および更新キャッシュ (%LOCALAPPDATA%\GenshinHelper)' + #13#10 +
          '• ブラウザ拡張機能の削除確認 (ブラウザ起動時)' + #13#10 + #13#10 +
          '再インストールして設定を残したい場合は「いいえ (No)」を選択してください。';
      end
      else if GetUILang() = 'ru' then
      begin
        PurgeMsg :=
          'Удалить также все пользовательские данные?' + #13#10 + #13#10 +
          '• Клавиши, язык, расположение HUD и библиотека маршрутов (%APPDATA%\GenshinHelper)' + #13#10 +
          '• Кэш карт HoYoLAB (~15 МБ) и кэш обновлений (%LOCALAPPDATA%\GenshinHelper)' + #13#10 +
          '• Запрос на удаление расширения браузера (если браузер открыт)' + #13#10 + #13#10 +
          'Выберите «Нет», если планируете переустановку и хотите сохранить настройки.';
      end
      else if GetUILang() = 'zh-hans' then
      begin
        PurgeMsg :=
          '是否同时彻底删除所有用户数据？' + #13#10 + #13#10 +
          '• 热键、语言、HUD 布局和已保存的路线库 (%APPDATA%\GenshinHelper)' + #13#10 +
          '• HoYoLAB 地图缓存（约 15 MB）和更新缓存 (%LOCALAPPDATA%\GenshinHelper)' + #13#10 +
          '• 提示移除浏览器扩展（如果浏览器已打开）' + #13#10 + #13#10 +
          '如果打算重新安装并保留现有设置，请选择「否」。';
      end
      else
      begin
        PurgeMsg :=
          'Do you also want to completely remove all user data?' + #13#10 + #13#10 +
          '• Hotkeys, language, HUD layout & saved route library (%APPDATA%\GenshinHelper)' + #13#10 +
          '• HoYoLAB map cache (~15 MB) & update cache (%LOCALAPPDATA%\GenshinHelper)' + #13#10 +
          '• Prompt to remove the Browser Extension (if your browser is open)' + #13#10 + #13#10 +
          'Choose No if you plan to reinstall and keep your existing settings.';
      end;
      GPurgeUserData := (MsgBox(PurgeMsg, mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES);
    end;

    if IsAnyAppProcessRunning() then
      StopRunningAppProcesses(GPurgeUserData);
  end
  else if (CurUninstallStep = usPostUninstall) and GPurgeUserData then
  begin
    RoamingDir := ExpandConstant('{userappdata}\GenshinHelper');
    LocalDir := ExpandConstant('{localappdata}\GenshinHelper');
    SafeDeleteTreeNoReparse(RoamingDir);
    SafeDeleteTreeNoReparse(LocalDir);

    if not UninstallSilent() then
    begin
      if GetUILang() = 'vi' then
      begin
        if GExtUninstallSignaled then
          DoneMsg :=
            'Đã xóa sạch hoàn toàn {#MyAppName} cùng toàn bộ dữ liệu người dùng!' + #13#10 + #13#10 +
            'Nếu hộp thoại gỡ Extension chưa hiện trên trình duyệt, bạn có thể mở chrome://extensions (hoặc Edge/Brave, hoặc Firefox about:addons) và bấm Remove thẻ Genshin Helper.'
        else
          DoneMsg :=
            'Đã xóa sạch hoàn toàn {#MyAppName} cùng toàn bộ dữ liệu người dùng!' + #13#10 + #13#10 +
            'Bước cuối (nếu bạn có cài Extension): mở chrome://extensions (hoặc Edge/Brave, hoặc Firefox about:addons) và bấm Remove thẻ Genshin Helper (hoặc bấm nút Gỡ Extension ngay trong Popup).';
      end
      else if GetUILang() = 'ja' then
      begin
        if GExtUninstallSignaled then
          DoneMsg :=
            '{#MyAppName} とすべてのユーザーデータを完全に削除しました！' + #13#10 + #13#10 +
            'ブラウザに拡張機能の削除確認が表示されない場合は、chrome://extensions (または Edge/Brave、Firefox は about:addons) を開いて Genshin Helper を削除してください。'
        else
          DoneMsg :=
            '{#MyAppName} とすべてのユーザーデータを完全に削除しました！' + #13#10 + #13#10 +
            '最終手順 (拡張機能を導入していた場合): chrome://extensions (または Edge/Brave、Firefox は about:addons) を開いて Genshin Helper を削除 (またはポップアップ内の「拡張機能を削除」をクリック) してください。';
      end
      else if GetUILang() = 'ru' then
      begin
        if GExtUninstallSignaled then
          DoneMsg :=
            '{#MyAppName} и все пользовательские данные полностью удалены!' + #13#10 + #13#10 +
            'Если диалог удаления в браузере не появился, откройте chrome://extensions (или Edge/Brave, либо about:addons в Firefox) и нажмите «Удалить» для Genshin Helper.'
        else
          DoneMsg :=
            '{#MyAppName} и все пользовательские данные полностью удалены!' + #13#10 + #13#10 +
            'Последний шаг (если расширение было установлено): откройте chrome://extensions (или Edge/Brave, либо about:addons в Firefox) и удалите Genshin Helper (или нажмите «Удалить расширение» в окне расширения).';
      end
      else if GetUILang() = 'zh-hans' then
      begin
        if GExtUninstallSignaled then
          DoneMsg :=
            '{#MyAppName} 及所有用户数据已彻底删除！' + #13#10 + #13#10 +
            '如果浏览器没有弹出移除对话框，请打开 chrome://extensions（或 Edge/Brave，Firefox 为 about:addons），点击移除 Genshin Helper。'
        else
          DoneMsg :=
            '{#MyAppName} 及所有用户数据已彻底删除！' + #13#10 + #13#10 +
            '最后一步（如果安装过扩展）：打开 chrome://extensions（或 Edge/Brave，Firefox 为 about:addons），移除 Genshin Helper（或点击弹窗中的「移除扩展」）。';
      end
      else
      begin
        if GExtUninstallSignaled then
          DoneMsg :=
            '{#MyAppName} and all user data have been completely removed!' + #13#10 + #13#10 +
            'If the browser removal dialog did not appear, open chrome://extensions (or Edge/Brave, or Firefox about:addons) and click Remove on Genshin Helper.'
        else
          DoneMsg :=
            '{#MyAppName} and all user data have been completely removed!' + #13#10 + #13#10 +
            'Final step (if you installed the Extension): open chrome://extensions (or Edge/Brave, or Firefox about:addons) and click Remove on Genshin Helper (or click Remove Extension inside its Popup).';
      end;
      MsgBox(DoneMsg, mbInformation, MB_OK);
    end;
  end;
end;

function EscapeJsonPath(const S: string): string;
var
  I: Integer;
  Ch: Char;
begin
  Result := '';
  for I := 1 to Length(S) do
  begin
    Ch := S[I];
    if Ch = '\' then
      Result := Result + '\\'
    else if Ch = '"' then
      Result := Result + '\"'
    else if Ch = #13 then
      Result := Result + '\r'
    else if Ch = #10 then
      Result := Result + '\n'
    else if Ch = #9 then
      Result := Result + '\t'
    else if Ch = '<' then
      Result := Result + '\u003c'
    else if Ch = '>' then
      Result := Result + '\u003e'
    else if Ord(Ch) < 32 then
      Continue
    else
      Result := Result + Ch;
  end;
end;

function RegisterElevatedScheduledTask(): Boolean;
var
  AppDir, AppExe, CreateParams: string;
  TaskService, RootFolder, TaskDef, TaskTrigger, TaskAction: Variant;
  ResultCode: Integer;
begin
  Result := False;
  if not IsInstallDirAdminProtected() then
    Exit;
  AppDir := RemoveBackslashUnlessRoot(Trim(ExpandConstant('{app}')));
  if (not IsSafeLocalInstallDir(AppDir)) or HasReparseInPath(AppDir) then
    Exit;
  AppExe := AppDir + '\{#MyAppExeName}';

  try
    TaskService := CreateOleObject('Schedule.Service');
    TaskService.Connect();
    RootFolder := TaskService.GetFolder('\');
    TaskDef := TaskService.NewTask(0);
    TaskDef.RegistrationInfo.Author := '{#MyAppPublisher}';
    TaskDef.RegistrationInfo.Description := 'Launch {#MyAppName} elevated in System Tray';
    TaskDef.Principal.Id := 'Author';
    TaskDef.Principal.LogonType := 3; // TASK_LOGON_INTERACTIVE_TOKEN
    TaskDef.Principal.RunLevel := 1; // TASK_RUNLEVEL_HIGHEST
    TaskDef.Settings.Enabled := True;
    TaskDef.Settings.AllowDemandStart := True;
    TaskDef.Settings.DisallowStartIfOnBatteries := False;
    TaskDef.Settings.StopIfGoingOnBatteries := False;
    TaskDef.Settings.ExecutionTimeLimit := 'PT0S';
    TaskDef.Settings.MultipleInstances := 0; // TASK_INSTANCES_PARALLEL

    if WizardIsTaskSelected('autostart') then
    begin
      TaskTrigger := TaskDef.Triggers.Create(9); // TASK_TRIGGER_LOGON
      TaskTrigger.Enabled := True;
    end;

    TaskAction := TaskDef.Actions.Create(0); // TASK_ACTION_EXEC
    TaskAction.Path := '"' + AppExe + '"';
    TaskAction.Arguments := '--minimized';
    TaskAction.WorkingDirectory := AppDir;

    // 6 = TASK_CREATE_OR_UPDATE, 3 = TASK_LOGON_INTERACTIVE_TOKEN
    // As text, not RegisterTaskDefinition with TaskDef itself: older Inno Setup releases a COM object that is
    // passed to a method once too often, and Setup crashed here in 9 of 240 installs.
    RootFolder.RegisterTask('{#ElevatedTaskName}', TaskDef.XmlText, 6, '', '', 3, '');
    Result := True;
    Exit;
  except
    Log('Schedule.Service RegisterTask failed: ' + GetExceptionMessage());
  end;

  if WizardIsTaskSelected('autostart') then
  begin
    CreateParams :=
      '/create /f /rl HIGHEST /sc ONLOGON /tn "{#ElevatedTaskName}" /tr "\"' +
      AppExe + '\" --minimized"';
    if Exec(ExpandConstant('{sys}\schtasks.exe'), CreateParams, ExpandConstant('{sys}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
      Result := (ResultCode = 0);
  end;
end;

procedure RelaunchAppAfterSilentUpdate();
var
  AppDir, AppExe: string;
  I, ResultCode, ErrorCode: Integer;
begin
  AppDir := RemoveBackslashUnlessRoot(Trim(ExpandConstant('{app}')));
  if (not IsSafeLocalInstallDir(AppDir)) or HasReparseInPath(AppDir) then
    Exit;
  AppExe := AppDir + '\{#MyAppExeName}';
  if not FileExists(AppExe) then
    Exit;

  if GInstallDirLocked and GTaskRegistered then
  begin
    if Exec(
      ExpandConstant('{sys}\schtasks.exe'),
      '/run /tn "{#ElevatedTaskName}"',
      ExpandConstant('{sys}'),
      SW_HIDE,
      ewWaitUntilTerminated,
      ResultCode
    ) and (ResultCode = 0) then
    begin
      for I := 1 to 10 do
      begin
        if IsMainAppRunning() then
          Exit;
        Sleep(250);
      end;
    end;
  end;

  if GInstallDirLocked then
    Exec(AppExe, '--minimized', AppDir, SW_SHOWNORMAL, ewNoWait, ResultCode)
  else
    ShellExecAsOriginalUser('', AppExe, '--minimized --no-elevate', AppDir, SW_SHOWNORMAL, ewNoWait, ErrorCode);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  AppDir, HostExe, ExtDir, ManifestPath, FirefoxManifestPath, PathJsPath, JsonText, FirefoxJsonText, JsText, InstallMode, InstallLang: string;
begin
  if CurStep = ssPostInstall then
  begin
    AppDir := ExpandConstant('{app}');
    HostExe := AppDir + '\{#MyHostExeName}';
    ExtDir := AppDir + '\extension';
    ManifestPath := AppDir + '\{#NativeHostName}.json';
    FirefoxManifestPath := AppDir + '\{#NativeHostName}.firefox.json';
    PathJsPath := AppDir + '\extension_path.js';

    JsonText :=
      '{' + #13#10 +
      '  "name": "{#NativeHostName}",' + #13#10 +
      '  "description": "Genshin Helper Native Messaging Host (Wake & Control Desktop Sync Server)",' + #13#10 +
      '  "path": "' + EscapeJsonPath(HostExe) + '",' + #13#10 +
      '  "type": "stdio",' + #13#10 +
      '  "allowed_origins": [' + #13#10 +
      '    "chrome-extension://{#FixedExtensionId}/"' + #13#10 +
      '  ]' + #13#10 +
      '}' + #13#10;
    SaveStringToFile(ManifestPath, Utf8Encode(JsonText), False);

    FirefoxJsonText :=
      '{' + #13#10 +
      '  "name": "{#NativeHostName}",' + #13#10 +
      '  "description": "Genshin Helper Native Messaging Host (Wake & Control Desktop Sync Server)",' + #13#10 +
      '  "path": "' + EscapeJsonPath(HostExe) + '",' + #13#10 +
      '  "type": "stdio",' + #13#10 +
      '  "allowed_extensions": [' + #13#10 +
      '    "{#FixedGeckoId}"' + #13#10 +
      '  ]' + #13#10 +
      '}' + #13#10;
    SaveStringToFile(FirefoxManifestPath, Utf8Encode(FirefoxJsonText), False);

    if GExistingInstall then
      InstallMode := 'update'
    else
      InstallMode := 'fresh';

    InstallLang := GetUILang();

    JsText :=
      'window.__GH_EXT_PATH = "' + EscapeJsonPath(ExtDir) + '";' + #13#10 +
      'window.__GH_INSTALL_MODE = "' + InstallMode + '";' + #13#10 +
      'window.__GH_INSTALL_LANG = "' + InstallLang + '";' + #13#10 +
      'window.__GH_PREV_VERSION = "' + EscapeJsonPath(GPrevVersion) + '";' + #13#10;
    SaveStringToFile(PathJsPath, Utf8Encode(JsText), False);

    GTaskRegistered := RegisterElevatedScheduledTask();
  end
  else if CurStep = ssDone then
  begin
    if ShouldRelaunchAfterSilentUpdate() then
      RelaunchAppAfterSilentUpdate();
  end;
end;
