; Installateur Windows de Tenet (Inno Setup 6), pour l'utilisateur courant, sans droits
; administrateur. Construit par .github/workflows/release.yml :
;   iscc /DVersion=0.1.0 /DSource=chemin\des\binaires packaging\windows\tenet.iss

#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef Source
  #define Source "..\..\target\release"
#endif

[Setup]
AppId={{6E3C2A57-8D0B-4C55-9C3E-7A1F0B2D4E61}
AppName=Tenet
AppVersion={#Version}
AppPublisher=Fabio Chelly
AppPublisherURL=https://github.com/fabiochelly/tenet
DefaultDirName={localappdata}\Programs\Tenet
DefaultGroupName=Tenet
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputBaseFilename=tenet-{#Version}-windows-x86_64-setup
OutputDir=..\..\dist
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\tenet.exe
ChangesEnvironment=yes

[Languages]
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "PATH : tenet"; Flags: unchecked

[Files]
Source: "{#Source}\tenet.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Source}\tenet-mago.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Tenet"; Filename: "{app}\tenet.exe"
Name: "{autodesktop}\Tenet"; Filename: "{app}\tenet.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
Filename: "{app}\tenet.exe"; Description: "{cm:LaunchProgram,Tenet}"; Flags: nowait postinstall skipifsilent

[Code]
function NeedsAddPath(Dir: string): boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;
