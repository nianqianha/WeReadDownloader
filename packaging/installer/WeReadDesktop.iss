; ============================================================================
;  WeReadDownloader —— Inno Setup 6 安装脚本
;
;  GUI 和下载组件按相邻的目录安装。只管理安装日志记录的文件，
;  保留既有导出、旧运行时中的未知文件和用户自建目录。
;  卸载器保留 Inno 原生的 unins000.* 供升级合并日志，再复制一份中文名副本供
;  注册表和开始菜单使用；转换失败时退回原生卸载器。
;
;  构建（产物只落在项目内，不写桌面）：
;     "%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe" packaging\installer\WeReadDesktop.iss
; ============================================================================

#define MyAppName "WeReadDownloader"
#define MyAppVersion "1.0.13"
#define MyAppPublisher "Kindle 桌面端项目"
#define MyUninstallerBase "卸载 WeReadDownloader"

[Setup]
AppId={{7C4B2E51-9A3D-4C7B-8E15-6F2A9D4B7C30}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
VersionInfoVersion={#MyAppVersion}

; 安装位置：默认 Program Files（写入需要管理员权限）。允许命令行用
; /CURRENTUSER 降级为「仅为我安装」，此时 {autopf} 解析到
; %LOCALAPPDATA%\Programs，非管理员机器/无提权环境下也能装上并测试。
; 目录名与 AppName 保持一致：之前叫 WeReadDesktop，而产品名已是
; WeReadDownloader，开始菜单里两个名字对不上，用户会以为是两个软件。
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
AllowNoIcons=yes
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

; 产物输出到项目内 release-installer\
OutputDir=..\..\release-installer
; 跟 AppName 一致。README 里写的是这个名字，改这里之前两边对不上，下载链接
; 指的是一个不存在的文件。
OutputBaseFilename=WeReadDownloader-Setup

Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\assets\weread-project.ico
; 升级时自动关闭正在运行的 WeReadDownloader：用 Windows Restart Manager
; （CloseApplications=force）检测占用要更新文件的进程并直接关闭，不再弹
; 「检测到程序正在运行，请手动关闭」的阻塞提示。AppMutex 正是那个手动关闭提示的
; 来源，所以不再声明；程序内的单实例守卫（rust-gui/src/core.rs claim_single_instance）不受影响。
; test_multi_account_isolation.test_installer_closes_the_running_apps 守住这条策略。
CloseApplications=force
RestartApplications=no
SetupLogging=yes
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\WeReadDesktop\WeReadDesktop.exe
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} 安装程序
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "创建主程序桌面快捷方式"; GroupDescription: "附加任务:"; \
    Flags: checkedonce

[Files]
Source: "..\..\release-fresh\WeReadDesktop\*"; DestDir: "{app}\WeReadDesktop"; \
    Flags: ignoreversion recursesubdirs createallsubdirs

; 下载组件
Source: "..\..\release-fresh\WeReadWorker\*"; DestDir: "{app}\WeReadWorker"; \
    Flags: ignoreversion recursesubdirs createallsubdirs

; 图标文件必须随程序一起安装：快捷方式的 IconLocation 只能写绝对路径，
; 写相对路径（..\assets\...）时 Windows 解析不到，桌面图标就变成空白
; （已实测：IconLocation 存成 '..\assets\weread-app.ico,0'，该路径不存在）。
Source: "..\assets\weread-app.ico"; DestDir: "{app}\assets"; \
    Flags: ignoreversion

; 许可证随安装包分发：LICENSE 为本程序自身（PolyForm Noncommercial 1.0.0，
; 2026-11-07 经全体版权人同意由 MIT 换入，见 WeReadDownloader#91），
; THIRD_PARTY_LICENSES.txt 为打包进 exe 的第三方库许可声明。自更新拉起的
; Setup.exe 装出去也含这两份，满足 MIT/BSD/Apache 的署名义务，
; 且不与未签名的 SmartScreen 警告产生额外风险。
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\THIRD_PARTY_LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyUninstallerBase}"; Filename: "{uninstallexe}"; WorkingDir: "{app}"; \
    IconFilename: "{app}\assets\weread-app.ico"

Name: "{group}\{#MyAppName}"; Filename: "{app}\WeReadDesktop\WeReadDesktop.exe"; \
    WorkingDir: "{app}\WeReadDesktop"; IconFilename: "{app}\assets\weread-app.ico"

Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\WeReadDesktop\WeReadDesktop.exe"; \
    WorkingDir: "{app}\WeReadDesktop"; IconFilename: "{app}\assets\weread-app.ico"; \
    Tasks: desktopicon

[Run]
Filename: "{app}\WeReadDesktop\WeReadDesktop.exe"; Description: "立即启动 {#MyAppName}"; \
    WorkingDir: "{app}\WeReadDesktop"; \
    Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallDelete]
Type: dirifempty; Name: "{app}\WeReadWorker\_internal"
Type: dirifempty; Name: "{app}\WeReadWorker"
Type: dirifempty; Name: "{app}\WeReadDesktop"
Type: dirifempty; Name: "{app}\assets"
Type: dirifempty; Name: "{app}"

[Code]
const
  UninstallAppGuid = '{7C4B2E51-9A3D-4C7B-8E15-6F2A9D4B7C30}';
  UninstallRegKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\' + UninstallAppGuid + '_is1';

function IsOwnUninstallLog(FileName: String): Boolean;
var
  Data: AnsiString;
  Size: Int64;
begin
  Result := False;
  if not FileSize64(FileName, Size) or (Size > 4194304)
    or not LoadStringFromFile(FileName, Data) then Exit;
  Result := (Copy(Data, 1, 24) = 'Inno Setup Uninstall Log')
    and (Copy(Data, 65, 38) = UninstallAppGuid);
end;

function ExistingLocalizedPairIsOurs(ExePath: String): Boolean;
var
  DatPath: String;
begin
  DatPath := ChangeFileExt(ExePath, '.dat');
  if not FileExists(ExePath) and not FileExists(DatPath)
    and not FileExists(ChangeFileExt(ExePath, '.msg')) then
  begin
    Result := True;
    Exit;
  end;
  // Only replace a Chinese-named copy whose uninstall log is ours. A foreign
  // file with the same name is left in place and the native name is kept.
  Result := FileExists(DatPath) and IsOwnUninstallLog(DatPath);
end;

procedure RemoveUninstallerFiles(ExePath: String);
begin
  DeleteFile(ChangeFileExt(ExePath, '.msg'));
  DeleteFile(ChangeFileExt(ExePath, '.dat'));
  DeleteFile(ExePath);
end;

function CopyVerified(Source, Dest: String): Boolean;
begin
  Result := CopyFile(Source, Dest, False)
    and (GetSHA256OfFile(Source) = GetSHA256OfFile(Dest));
  if not Result then
    DeleteFile(Dest);
end;

procedure LocalizeUninstaller();
var
  SourceExe, SourceDat, SourceMsg: String;
  TargetExe, TargetDat, TargetMsg: String;
  StageExe, StageDat, StageMsg: String;
  HasMsg: Boolean;
begin
  SourceExe := ExpandConstant('{uninstallexe}');
  if SourceExe = '' then Exit;
  TargetExe := ExpandConstant('{app}\{#MyUninstallerBase}.exe');
  if CompareText(SourceExe, TargetExe) = 0 then Exit;
  SourceDat := ChangeFileExt(SourceExe, '.dat');
  SourceMsg := ChangeFileExt(SourceExe, '.msg');
  TargetDat := ChangeFileExt(TargetExe, '.dat');
  TargetMsg := ChangeFileExt(TargetExe, '.msg');
  StageExe := ChangeFileExt(TargetExe, '.new.exe');
  StageDat := ChangeFileExt(StageExe, '.dat');
  StageMsg := ChangeFileExt(StageExe, '.msg');

  if not FileExists(SourceExe) or not FileExists(SourceDat) then Exit;
  if not IsOwnUninstallLog(SourceDat) then Exit;
  if not ExistingLocalizedPairIsOurs(TargetExe) then Exit;

  // Build a complete pair first. The canonical unins000.* files are never
  // touched, so Inno can keep merging upgrade logs.
  RemoveUninstallerFiles(StageExe);
  if not CopyVerified(SourceExe, StageExe) then Exit;
  if not CopyVerified(SourceDat, StageDat) then
  begin
    RemoveUninstallerFiles(StageExe);
    Exit;
  end;
  HasMsg := FileExists(SourceMsg);
  if HasMsg and not CopyVerified(SourceMsg, StageMsg) then
  begin
    RemoveUninstallerFiles(StageExe);
    Exit;
  end;

  // Keep a working uninstaller registered while swapping the visible copy.
  RegWriteStringValue(HKA, UninstallRegKey, 'UninstallString', '"' + SourceExe + '"');
  RegWriteStringValue(HKA, UninstallRegKey, 'QuietUninstallString', '"' + SourceExe + '" /SILENT');
  RemoveUninstallerFiles(TargetExe);
  if not RenameFile(StageDat, TargetDat) then
  begin
    RemoveUninstallerFiles(StageExe);
    Exit;
  end;
  if HasMsg and not RenameFile(StageMsg, TargetMsg) then
  begin
    DeleteFile(TargetDat);
    RemoveUninstallerFiles(StageExe);
    Exit;
  end;
  if not RenameFile(StageExe, TargetExe) then
  begin
    RemoveUninstallerFiles(TargetExe);
    RemoveUninstallerFiles(StageExe);
    Exit;
  end;
  if not FileExists(TargetExe) or not FileExists(TargetDat)
    or (GetSHA256OfFile(TargetExe) <> GetSHA256OfFile(SourceExe))
    or (GetSHA256OfFile(TargetDat) <> GetSHA256OfFile(SourceDat)) then
  begin
    RemoveUninstallerFiles(TargetExe);
    Exit;
  end;

  RegWriteStringValue(HKA, UninstallRegKey, 'UninstallString', '"' + TargetExe + '"');
  RegWriteStringValue(HKA, UninstallRegKey, 'QuietUninstallString', '"' + TargetExe + '" /SILENT');
  if not WizardNoIcons then
    CreateShellLink(
      ExpandConstant('{group}\{#MyUninstallerBase}.lnk'),
      '卸载 {#MyAppName}',
      TargetExe,
      '',
      ExpandConstant('{app}'),
      ExpandConstant('{app}\assets\weread-app.ico'),
      0,
      SW_SHOWNORMAL);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssDone then
  begin
    RemoveDir(ExpandConstant('{app}\WeReadWorker\_internal'));
    try
      LocalizeUninstaller();
    except
      Log('Uninstaller kept native name: ' + GetExceptionMessage());
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  RunningExe, CanonicalExe, CanonicalDat: String;
begin
  if CurUninstallStep <> usUninstall then Exit;
  RunningExe := ExpandFileName(ParamStr(0));
  CanonicalExe := ExpandConstant('{app}\unins000.exe');
  if CompareText(RunningExe, ExpandFileName(CanonicalExe)) = 0 then Exit;
  CanonicalDat := ChangeFileExt(CanonicalExe, '.dat');
  // The localized copy is uninstalling; remove the native pair Inno does not
  // know about so the directory can be removed completely.
  if FileExists(CanonicalDat) and IsOwnUninstallLog(CanonicalDat) then
  begin
    DeleteFile(ChangeFileExt(CanonicalExe, '.msg'));
    DeleteFile(CanonicalDat);
    DeleteFile(CanonicalExe);
  end;
end;

procedure InitializeUninstallProgressForm();
begin
  UninstallProgressForm.Caption := '{#MyAppName} 卸载';
end;
