# Installation and Launch

NextFiler has no installer. It runs by simply placing one executable file.

## System requirements

| Item | Details |
| --- | --- |
| OS | Windows 10 / Windows 11 (64-bit, x64) |
| Installation | Not needed (just place the executable) |
| Additional runtimes | Not needed |

## Getting NextFiler

Download the latest `nextfiler-<version>-x64.zip` from the
[Releases page](https://github.com/kodamanaoki/nextfiler/releases).

The zip contains the following.

| File | Contents |
| --- | --- |
| `nextfiler.exe` | The program itself |
| `README.md` | What to read first after extracting |
| `config.toml.example` | A sample configuration file |
| `CHANGELOG.md` | What changed in each version |
| `docs\` | This guide |
| `LICENSE` / `THIRD-PARTY-NOTICES.md` / `THIRD-PARTY-LICENSES.md` | The license, and notices for the third-party software that is bundled |
| `SBOM.cdx.json` | The third-party software listed in `THIRD-PARTY-LICENSES.md`, as a machine-readable software bill of materials (CycloneDX 1.6) |

For those who already use NextFiler and only want to replace the executable, `nextfiler.exe` alone
is also available on the same page.

The Releases page shows a SHA-256 value for each file. To check a download, run
`Get-FileHash .\<file> -Algorithm SHA256` in PowerShell and compare the result with that value.
If they differ, do not use the file; download it again.

## Choosing where to put it

Extract the contents of the zip as they are into a folder of its own (see below). **Choose a folder
you can write to.**

NextFiler saves its settings in `config.toml` in the **same folder** as the executable. If you put it
in a place where writing is restricted, such as under `C:\Program Files`, the window position and
display settings are not saved.

**Give NextFiler a folder of its own**, and do not run it straight from `Downloads` or from another
folder that collects files from many places. NextFiler loads system libraries only from the Windows
system folder, but it reads its settings files from the folder of the executable as they are, so
anything that can write to that folder can change what NextFiler does. For the same reason, do not
put it in a folder that other user accounts on the PC can write to.

Example location:

```text
C:\Users\<user name>\Tools\nextfiler\
    nextfiler.exe
    config.toml.example  ← a sample for writing settings by hand
    config.toml          ← created by the app after the first launch
    docs\                ← this guide
```

It also works from a portable drive such as a USB stick. The settings stay in the same folder, so
you can carry it to another PC as it is. However, **only the items related to cloud and network
connections stay on the PC** (see below). On the PC you carry it to, you register the connections and
sign in again.

## Launching

Double-click `nextfiler.exe`. The configuration file is created automatically on the first launch.

On the first launch, Windows SmartScreen may show a warning. `nextfiler.exe` is not digitally
signed, so the publisher is shown as unknown. After checking `nextfiler.exe` against the SHA-256
value the Releases page shows for it (see "Getting NextFiler"), choose "More info" and then "Run
anyway".

On Windows 11 with Smart App Control turned on, Windows may instead block `nextfiler.exe` with no
option to run it. This happens because `nextfiler.exe` is not digitally signed, and it can happen
until the releases are signed. Smart App Control does not let you make an exception for a single
app.

## The configuration file and the files created next to it

The app creates all of these in the same folder as the executable.

| File | Contents |
| --- | --- |
| `config.toml` | The settings. The app reads and writes it. You can also edit it by hand |
| `config.toml.bak` | One generation of the contents just before the first save in that launch (that is, the contents from before the launch) |
| `config.toml.invalid` | The original configuration file, set aside when it could not be read |
| `tags.toml.invalid` | The original tag file, set aside when it could not be read |
| `tab_sets.toml.invalid` | The original tab set file, set aside when it could not be parsed |
| `tags.toml` | The tags you attached to files |
| `tab_sets.toml` | Saved tab sets |
| `folder_sizes.toml` | The folder size cache |
| `operation_log.jsonl` | The operation log. The full paths of the files you operated on remain in **plain text** |
| `logs\nextfiler.log` | The app's diagnostic log, including any internal error (see [Troubleshooting](troubleshooting.md#the-app-closed-unexpectedly)). New lines are added at the end; it is not trimmed |
| `cache\gdrive-icons\` | The icons of Google Docs, Sheets and the other Google file types in Google Drive. It is created only on a PC without Google Drive for desktop. You can delete it; the app just fetches the icons again next time |
| `virtual-trash\` | The folder where Virtual Trash sets items aside. It holds the contents of deleted items, so it can take up a lot of space |

As a sample for writing settings by hand, the zip includes `config.toml.example`. It lists the main
items with comments, so copy it under the name `config.toml` and keep only the items you want to
change (you do not need to write all of them). The same file is also in the
[repository](https://github.com/kodamanaoki/nextfiler/blob/main/config.toml.example).

The app never reads `config.toml.bak` or the `.invalid` files. They are for putting back by hand,
each into the file it came from: `config.toml.bak` and `config.toml.invalid` into `config.toml` when
you have lost your settings (see [Troubleshooting](troubleshooting.md#i-lost-my-settings)),
`tags.toml.invalid` into `tags.toml` and `tab_sets.toml.invalid` into `tab_sets.toml`. An `.invalid`
file is one the app could not read, so correct its contents before you put it back.

### Stored on the PC (`%APPDATA%\nextfiler\`)

When you connect to cloud storage or network shares, the following is saved **on the PC, not in the
executable's folder**.

| Contents | Applies to |
| --- | --- |
| Registered connections (server name, user name, port, and so on) | SMB / SFTP / FTP / WebDAV / S3 / Seafile / MEGA |
| Credentials such as passwords and keys | Those of the above for which you chose to save them |
| Sign-in data (access tokens) | SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud |
| Client secrets you registered in the Settings dialog (`google_drive_client_secret.dat`, `box_client_secret.dat`) | Google Drive / Box |
| Records of the server identity accepted on the first connection | SFTP host keys, FTPS / WebDAV (HTTPS) certificates |

Credentials and sign-in data are **encrypted and tied to your Windows account**, so they cannot be
decrypted even if you copy the files to another user or another PC.

## Using cloud storage

To use SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud, each service needs some
preparation. See [Cloud storage setup](cloud-setup.md).

Network shares (SMB / SFTP / FTP / WebDAV / S3 / Seafile / MEGA) can be added from the connection
management in the app without any preparation.

## Checking for updates

At startup, NextFiler checks whether a newer version has been released, and shows a notice if there
is one.

- It checks only the published release information, and does not send anything that identifies the
  user.
- It does not ask again until 24 hours have passed since the last check.
- Clicking the notice opens the release page in the default browser. **It does not download or
  update automatically.** Replacing `nextfiler.exe` with the new one is a manual task.
- If the check fails, for example because you are offline, no warning appears and startup is not
  slowed down.

To turn the check off, write the following in `config.toml`. NextFiler then makes no network request
for it at all.

```toml
[update_check]
enabled = false
```

## Replacing with a newer version

Quit NextFiler, then overwrite `nextfiler.exe` with the new one. If you leave `config.toml` as it is,
your settings carry over.

The Releases page has both the zip and `nextfiler.exe` alone. If you only replace the executable,
the single file is more convenient. When you replace from the zip, take care not to overwrite
`config.toml` (the zip does not contain a `config.toml`, so extracting its contents as they are
never erases yours).

## Uninstalling

1. In the Settings dialog, turn off the following if you turned them on, and press "OK":
   - "Start NextFiler when I sign in to Windows" under *General > Startup*
   - "Add to the File Explorer context menu" under *General > Explorer integration* (otherwise the
     "Open with NextFiler" entry stays in File Explorer's right-click menu and points to an
     executable that no longer exists)
2. Quit NextFiler.
3. Delete the folder where you placed `nextfiler.exe`, along with everything in it (the
   configuration file, tags, tab sets, the operation log and Virtual Trash's set-aside folder go
   with it. If you want to restore the items set aside there, take them out first).
4. Delete the `%APPDATA%\nextfiler\` folder. If you have ever connected to cloud storage or a
   network, [the items described above](#stored-on-the-pc-appdatanextfiler) remain there.

The registry is used only by the two settings in step 1, and only for your user account:

- Starting at sign-in writes the value `NextFiler` to
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
- Explorer integration writes the `NextFiler` key under `shell` of
  `HKCU\Software\Classes\Directory`, `HKCU\Software\Classes\Directory\Background` and
  `HKCU\Software\Classes\Drive`.

If you turned both off in step 1, there is nothing else to remove. If you already deleted NextFiler
and the right-click entry remains, remove it with the commands in
["Open with NextFiler" in File Explorer](configuration.md#open-with-nextfiler-in-file-explorer).
