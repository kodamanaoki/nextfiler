# Cloud Storage and Network Setup

From NextFiler you can open cloud storage and shares on the network with the same operations as a
local drive. The steps to get started differ by service.

| Kind | Service | Preparation needed |
| --- | --- | --- |
| Network | SMB / SFTP / FTP / WebDAV / S3 / Seafile / MEGA | **None.** Just register the server and account inside the app |
| Cloud | SharePoint / OneDrive / pCloud | Just turn on the display and sign in |
| Cloud | Google Drive / Box / Dropbox | **You must register the connection details yourself** |

## Connecting to network shares

From the *Network* menu, choose the kind you want to connect to.

| Menu item | Contents |
| --- | --- |
| Connect to SMB Share... | Windows file sharing, NAS |
| Connect to SFTP Server... | File transfer over SSH |
| Connect to FTP Server... | FTP / FTPS |
| Connect to WebDAV Server... | WebDAV, such as Nextcloud / ownCloud |
| Connect to S3 Storage... | Amazon S3 and S3-compatible storage |
| Connect to Seafile... | Libraries on a Seafile server (the sync client is not needed) |
| Connect to MEGA... | The MEGA (mega.nz) cloud drive (MEGAsync is not needed) |

### SFTP

With "Connect to SFTP Server...", enter the host, the port (22 if left empty) and the user name, and
choose how to authenticate:

| Authentication | What you enter |
| --- | --- |
| Password | The password |
| Private key file | The key file and its passphrase, if it has one |
| SSH agent | Nothing more. The key stays in the running agent (OpenSSH's `ssh-agent` service, Pageant, or the agent named by `SSH_AUTH_SOCK`), which signs for NextFiler |

You can also type an address such as `sftp://alice@example.com:22/home/alice` in the address bar;
if that server is not registered yet, the same dialog opens with the values filled in.

- **The first time you connect to a server, NextFiler shows its host key fingerprint** and asks
  whether to trust it. Compare it with the fingerprint the server's administrator gives you. From
  then on the same key is required. If the server presents a different key, a warning appears; a
  changed key can also mean that someone is intercepting the connection, so answer *Yes* only when
  you know the key was replaced.
- With "Save credentials", the password, or the private key file's location and its passphrase, is
  saved encrypted. The key file itself is not copied, so moving or deleting it breaks the saved
  connection. Without "Save credentials", you connect through the dialog again after restarting the
  app.
- One server (host and port) holds one connection: connecting to it as another user replaces the
  earlier one. An address with a different user name (letter case included) is not opened with the
  saved connection: the connection dialog opens with that user name filled in. An address without a
  user name uses the saved connection.
- "Edit" in "Manage Connections..." does not remember the authentication method or the password;
  enter them again.
- Copying or moving within the same server downloads and uploads the data again (SFTP has no
  server-side copy). Renaming is done on the server.
- SFTP has no trash, so a deleted item is first set aside in NextFiler's Virtual Trash and can be
  put back with Undo
  ([Virtual Trash](configuration.md#keeping-items-deleted-where-there-is-no-recycle-bin-virtual-trash)).
  A deletion with `Shift+Delete`, or when the retention days is set to `0`, cannot be undone.
- Only the modified time can be changed (SFTP has no created time), and not through a symbolic
  link. Keyboard-interactive (one-time password) login is not supported.
- Opening a file with `Enter`, a double-click or `X` fetches it to a temporary copy and opens that
  in the associated app (a shortcut, `.lnk` or `.url`, still opens its target). The copy is
  read-only: to change the file and send it back, use *Edit* (`E`) (not possible inside a nested
  archive or an archive other than ZIP). Temporary copies are kept in `%TEMP%` and removed after a
  day. The same applies to FTP, S3, MEGA, devices (MTP/PTP) and files inside an archive. The copy
  is marked as coming from the Internet, so a program or a script opened this way shows the Windows
  security warning or SmartScreen first, as a downloaded one does. A file inside an archive instead
  carries the mark of the archive itself, as when Explorer extracts it: a ZIP downloaded with a
  browser passes its warning on, and an archive without a mark (or one from a trusted zone) opens
  its files without one.
- A symbolic link to a folder opens as the folder (`Enter`, a double-click or `X`); the address
  shows the link's path.
  A link whose target is missing shows a notice naming the link.

### FTP / FTPS

With "Connect to FTP Server...", enter the host, the port (21 if left empty), the user name and the
password, or tick "Anonymous connection" for a server that allows anonymous login.

"Use FTPS (TLS) (recommended)" is on by default. It encrypts the password, the folder listings and the file
contents. NextFiler uses *explicit* FTPS: it connects to the normal FTP port and switches to TLS
there. A server that offers only *implicit* FTPS (usually port 990) cannot be used. Turn the box
off only for a server without TLS; plain FTP sends everything, the password included, unencrypted.

You can also type an address such as `ftps://alice@example.com/pub` (or `ftp://` for plain FTP) in
the address bar; if that server is not registered yet, the same dialog opens with the values filled
in.

- **The first time you connect with FTPS, NextFiler shows the server certificate's fingerprint**
  and asks whether to trust it. Compare it with the fingerprint the server's administrator gives
  you. Self-signed certificates, common on NAS devices, are accepted the same way. From then on the
  same certificate is required. When the certificate changes — also when it is renewed — opening
  the server fails with an error; typing the address again does not help. Connect again with
  "Connect to FTP Server..." or "Edit" in "Manage Connections...": a warning then shows the old and
  the new fingerprint. A changed certificate can also mean that someone is intercepting the
  connection, so answer *Yes* only when you know it was replaced.
- With "Save credentials", the password is saved encrypted. Without it — anonymous connections
  included — you connect through the dialog again after restarting the app.
- `ftp://` and `ftps://` to the same server are separate connections. Each holds one user:
  connecting as another user replaces the earlier one.
- "Edit" in "Manage Connections..." does not remember the password or "Anonymous connection";
  enter them again.
- NextFiler uses extended passive mode (`EPSV`) only. A server without `EPSV` (one that offers only
  `PASV`), or a server or firewall that allows only active mode, cannot be used.
- Copying or moving within the same server downloads and uploads the data again (FTP has no
  server-side copy). Renaming is done on the server. An interrupted transfer starts again from the
  beginning.
- FTP has no trash, so a deleted item is first set aside in Virtual Trash and can be put back with
  Undo, as for SFTP.
- Creating a new file replaces a file of the same name if one appears at the same moment, so
  creating checksum files and converting text files are not available on FTP.
- Only the modified time can be changed, and only on servers that support it (vsftpd, for example,
  does not). The server reports times in its own time zone without saying which, and NextFiler
  reads them as UTC, so on a server that does not run in UTC the times are off by the server's
  offset (a server in Japan that reports 10:00 is shown as 19:00 in Japan). For items older than
  about six months the server reports only the date.
- File names must be UTF-8. Names stored in another encoding are shown garbled and cannot be opened.
- A file opened with `Enter` is a read-only temporary copy, as for SFTP. A symbolic link to a
  folder cannot be opened as the folder; go to the folder it points to by that folder's own path.

### WebDAV

With "Connect to WebDAV Server...", enter the host, the port (443, or 80 without HTTPS, if left
empty), the base path, the user name and the password, or tick "Connect without credentials" for a
server that needs no sign-in. The method (Basic or Digest) is chosen automatically to match the
server.

The base path is the folder on the server where WebDAV starts; it opens first after connecting.
Leave it empty for a server that serves WebDAV from its root. Nextcloud and ownCloud serve it below
the user's own path, so the root does not work there:

| Server | Base path |
| --- | --- |
| Nextcloud, ownCloud | `/remote.php/dav/files/<user name>` (the older `/remote.php/webdav` also works) |

You can also paste the whole WebDAV address that the server shows (for example Nextcloud's
*Files settings > WebDAV*) into the base path; only its path is used. Escaped characters in it are
not converted back: if the address contains `%` codes, such as `%40` for `@` or `%20` for a space,
type the path with the real characters instead (`/remote.php/dav/files/alice@example.com`).

"Use HTTPS (recommended)" is on by default and encrypts the password and the file contents. Turn it
off only for a server without HTTPS; plain HTTP sends everything unencrypted.

You can also type an address such as `davs://alice@cloud.example.com/remote.php/dav/files/alice`
(or `webdav://` for plain HTTP) in the address bar; if that server is not registered yet, the same
dialog opens with the values filled in, the path as the base path.

- **The first time you connect with HTTPS, NextFiler shows the server certificate's fingerprint**
  and asks whether to trust it, as for FTPS: self-signed certificates, common on NAS devices, are
  accepted the same way, and from then on the same certificate is required. When the certificate
  changes — also when it is renewed — opening the server fails with a connection error (it does not
  say that the certificate changed). Connect again with "Connect to WebDAV Server..." or "Edit" in
  "Manage Connections...": a warning then shows the old and the new fingerprint. A changed
  certificate can also mean that someone is intercepting the connection, so answer *Yes* only when
  you know it was replaced. Trusting a server for FTPS does not trust it for WebDAV.
- With "Save credentials", the password is saved encrypted. Without it, you connect through the
  dialog again after restarting the app. A connection without credentials reconnects by itself.
- `webdav://` and `davs://` to the same server are separate connections. Each holds one user:
  connecting as another user replaces the earlier one.
- "Edit" in "Manage Connections..." does not remember the base path or the password; enter them
  again (for Nextcloud and ownCloud the connection fails without the base path).
- Copying or moving within the same server is done on the server, without downloading the data.
- Deleting on Nextcloud or ownCloud moves the item to the server's own trash, where you restore it
  from the server's web page ("Deleted files"). On other WebDAV servers a deleted item is first set
  aside in Virtual Trash and can be put back with Undo, as for SFTP.
- Times and attributes cannot be changed.
- Opening a file with `Enter`, a double-click or `X` does not download it: NextFiler hands its web
  address, without your password, to the browser, which asks you to sign in again if the server
  requires it. An Office document opens directly in the Office app only on a connection without
  credentials (and, over HTTPS, only when Windows itself trusts the server's certificate). To change
  a file and send it back from NextFiler, use *Edit* (`E`).
- There is no file locking: another person or app can change the same file at the same time.
- A cancelled upload can leave the part already sent on the server as an incomplete file; delete
  it, or copy the file again.

### S3

With "Connect to S3 Storage...", enter the following and sign in with an access key (there is no
anonymous access):

- **Endpoint** — the host name of the service. You can paste the whole endpoint URL from the
  service's console: the `https://` and anything after the host name are dropped, and a `:port` is
  taken into the port. The `http://` or `https://` you paste does not change "Use HTTPS
  (recommended)": for a server without HTTPS (often MinIO), turn the box off yourself, or the
  connection fails with a connection error.
- **Port** — 443 with "Use HTTPS (recommended)", or 80 without it, if left empty.
- **Region** — `us-east-1` if left empty.
- **Bucket / path** — where to start. Leave it empty to start from the list of buckets.
- **Access key ID** and **Secret access key**.

| Service | Endpoint | Region |
| --- | --- | --- |
| Amazon S3 | `s3.<region>.amazonaws.com` | the bucket's region, for example `ap-northeast-1` |
| Wasabi | `s3.<region>.wasabisys.com` | that region |
| Cloudflare R2 | `<account id>.r2.cloudflarestorage.com` | `auto` |
| MinIO or your own server | its host name and port | as the server requires; for a server without HTTPS, turn off "Use HTTPS (recommended)" |

On Amazon S3 the region must be the one the bucket is in: with a wrong region every operation
fails, and connecting shows an error that tells you to check the region.

You can also type an address such as `s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com/my-bucket`
(or `s3http://` for plain HTTP) in the address bar. **`s3://` is the HTTPS one**, the other way
round from FTP and WebDAV. If that endpoint is not registered yet, the dialog opens with the values
filled in. You can register several access keys for one endpoint; put the access key ID in the
address to choose one (with only one registered, it can be left out).

- A key limited to one bucket can be registered by entering that bucket in "Bucket / path". With
  it left empty, the key must be allowed to list buckets (`s3:ListAllMyBuckets`).
- The server's certificate is checked by Windows, and NextFiler shows no fingerprint prompt. An
  HTTPS server with a self-signed certificate or one from a private CA that Windows does not trust
  cannot be used; use plain HTTP (`s3http://`) for it.
- With "Save credentials", the secret access key and the region are saved encrypted. Without it,
  you go through the dialog again after restarting the app, entering the region again too.
- "Edit" in "Manage Connections..." does not remember the region, the secret access key or the
  path. The region goes back to `us-east-1`, so enter it again.
- Copying or moving within the same connection is done on the server, without downloading the
  data. Moving and renaming are "copy, then delete", so a large folder takes time.
- Deleting is permanent on the server. A normal delete sets the items aside in Virtual Trash and
  can be undone, as for SFTP. Older versions kept by a bucket with versioning are not visible from
  NextFiler.
- Buckets cannot be created, deleted or renamed; use the AWS console or CLI.
- Times and attributes cannot be changed, and a copy gets a new modified time.
- Opening a file with `Enter` opens a read-only temporary copy, as for SFTP. To change a file and
  send it back from NextFiler, use *Edit* (`E`).
- A file and a folder with the same name (an object `foo` and objects under `foo/`) are both shown,
  but copying, moving and deleting them is refused.
- When an upload is cancelled, the file that was being sent is not left half-written, and a file of
  the same name that was already there is not damaged. Files that had finished before the cancel
  stay.

### Seafile

With "Connect to Seafile...", enter the server name, the port, the user name (email address) and the
password. For an account that uses two-factor authentication, also enter the authenticator code (6
digits). (If you connect with it empty, the dialog opens again with a message asking for the code.)
Keep "Use HTTPS (recommended)" checked unless the server only offers plain HTTP.

You can also type an address such as `seafile://seafile.example.com` (or `seafilehttp://` for plain
HTTP) in the address bar; if you are not connected to that server yet, the same dialog opens with the
values filled in.

- Only the **access token** issued by Seafile is saved; the password is not saved. With "Save
  credentials", the token is kept for the next launch. Without it, you connect through the dialog
  again after restarting the app.
- When connected, the list of libraries opens. Libraries with the same name (your own and one shared
  with you, for example) are listed separately. The address bar shows the library's ID, not its name.
- **Encrypted libraries cannot be opened** (they appear in the list, but trying to open one shows a
  message that it cannot be opened). In a library shared read-only, the items inside carry a
  read-only mark and writing fails.
- Deleted items go into the Seafile library's trash (you can restore them from Seafile's web
  interface). They are not a target of NextFiler's Undo.
- You cannot create, delete or rename a library itself, or change dates and times. Items whose names
  contain `\` or `:` may not be copyable or movable (rename them in Seafile's web interface).
- Deleting a connection does not revoke the token on the server (that would also sign out other
  apps using the same account). To revoke it, do so from Seafile's web interface.

### MEGA

With "Connect to MEGA...", enter the email address and the password. For an account that uses
two-factor authentication, also enter the authenticator code. (If you connect with it empty, the
dialog opens again with a message asking for the code.) Typing `mega://` in the address bar while
you are not connected opens the same dialog.

- Only the **session** issued by MEGA is saved; the password is not saved. From the next time you can
  resume without the password. If you clear "Stay signed in (save the session)", the connection lasts
  until you close the app.
- When connected, the root of the Cloud Drive opens. MEGA decrypts both contents and names on the
  device, so the first display fetches the file list of the whole account (this takes a little time
  with many files; about 8 seconds for 50,000 items). After that only the changes are received, so a
  change made on another device or in a browser shows up when you reopen the list (`F5` or the like)
  about 10 seconds later.
- **Items with the same name can sit side by side** in the same folder (MEGA does not refuse this).
  When you create, rename, copy or move something from NextFiler, a name that already exists is
  confirmed or the operation fails. The address bar shows the node handle (an alphanumeric ID), not
  the folder name.
- Deleted items go into MEGA's trash and can be put back in their original place with Undo.
  "Permanently delete" does not go through the trash and cannot be undone.
- The trash and the Vault (Backups) do not appear in the list. Copying or moving that overwrites a
  folder, and changing dates and times, are not possible.
- Tags follow an item when it is moved or renamed within MEGA, and when it is copied or moved to MEGA
  from elsewhere. They are not attached to an item copied within MEGA.
- Deleting a connection also closes the session on the server (a MEGA session is separate for each
  connection and does not affect sign-ins of other apps or browsers).

A connection target you have connected to once is saved, and from "Manage Connections..." you can list,
edit, disconnect and delete it. For SMB, "Manage SMB Connections..." has "New Connection...",
"Reconnect" and "Disconnect & Remove" (there is no edit). When you disconnect or delete it, the
tabs that had that connection target open (including background tabs) go back to
Home. The same happens when you sign out of a cloud service.

## Connecting a phone or camera (USB)

Connect a smartphone or digital camera (a device that supports MTP / PTP) with a USB cable and
choose **"File transfer"** on the device (for a camera, put it in a state where it can import to the
PC); it then appears under **Devices** in the tree on the left by the device's name. No settings or
registration are needed. When you open it, storages such as "Internal shared storage" are listed.

- You can copy, create folders, rename and delete. Copying and moving between the computer and the
  device uses the same operations.
- A device has no Recycle Bin, so a deleted item is first set aside in NextFiler's Virtual Trash and
  can be put back with Undo ([Virtual Trash](configuration.md#keeping-items-deleted-where-there-is-no-recycle-bin-virtual-trash)).
  A deletion with `Shift+Delete`, or when the retention days is set to `0`, cannot be undone. A
  normal delete that exceeds the size limit of Virtual Trash stops with an error without deleting
  anything. Renaming is not possible when the device does not accept it.
- You cannot change dates and times. The modified time of a file copied from the computer to the
  device is the time it was copied.
- When you plug or unplug a device, *Devices* in the tree and the list are updated automatically.
  *Devices* appears in the tree only while a device is connected: it shows up when you connect the
  first one and disappears when you unplug the last one. If you collapsed it, it comes back
  collapsed.
  On Android, the device counts as connected from the moment you choose "File transfer" as the USB
  use.
- If you try to open the location of a device that is not connected, "The device … is not connected"
  is shown. Reconnect the cable and choose "File transfer" on the device.
- When you connect two devices with the same name, the second and later ones get a number, like
  "Name (2)" and "Name (3)".
- While the device's screen is locked, it can stop responding and operations can fail. Unlock it and
  try again.

## Showing cloud storage

**Cloud services are not shown on the left by default.** Turn on only the services you use.

Check them under *Network > Services* in the Settings dialog, or write them in `config.toml`.

```toml
[onedrive]
enabled = true

[google_drive]
enabled = true
```

Once turned on, the service appears in the tree on the left. From the *Network* menu, choose "Sign in
to Microsoft 365", "Sign in to Google Drive" or the like to open the sign-in screen.

### Synced folders (no setup needed)

If you have installed the **desktop app** of OneDrive, iCloud Drive, Dropbox, Google Drive, Box or
the like and are syncing, **without any setup** *Synced folders* appears in the tree on the left and
lists the synced folders of each service. The contents are ordinary folders on the PC, so no sign-in
is needed (and it is unrelated to the cloud display setting above).

- What it picks up: folders registered with Windows' sync mechanism (Cloud Files), Dropbox's sync
  folder, the folders that Google Drive (the desktop version) mirrors (My Drive, and the folders
  synced under "My Computer"), Box Drive's sync folder (listed under the name "Box"), the local
  folders set up with pCloud's "Sync", and the sync folders and backup folders of MEGA (the MEGA
  Desktop App). Google Drive and pCloud folders are listed with the folder name added to the English
  service name, like "Google Drive - My Drive" and "pCloud - Photos". For MEGA, the default sync is
  listed under the name "MEGA", and other syncs and backups are listed with the sync's name added,
  like "MEGA - Photos". Any sync app that supports Cloud Files is displayed together, whatever kind
  of app it is.
- The virtual drive (such as `G:`) used when you use Google Drive in "streaming" mode is listed under
  *Drives*, not here.
- The virtual drive of pCloud Drive (such as `P:`) is also listed under *Drives*, not here. While you
  are signed out of pCloud, the pCloud sync folders are not shown (when the change is reflected is as
  described under "Read at startup" below).
- MEGA is not shown while you are signed out (when the change is reflected is as described under
  "Read at startup" below). It is also not shown if you have turned off the display in Explorer's
  navigation pane in MEGA's settings. Syncs and backups are not distinguished and are listed the
  same way.
- For Nutstore (Jianguoyun), the whole cloud is listed under the name "Nutstore", and the folders
  you "sync locally" are listed folder by folder, like "Nutstore-ABC". When you sign out of
  Nutstore, neither is shown (when the change is reflected is as described under "Read at startup"
  below). Signing out ends the local sync on the Nutstore side, and it does not come back when you
  sign in again. The folder and its contents remain as an ordinary folder at the sync destination.
- When there are several folders with the same name (for example, when several accounts are
  registered in SeaDrive), part of the location (such as the folder name) is added in parentheses
  just enough to tell them apart, like "SeaDrive (admin)" and "SeaDrive (alice)". The display of
  folders whose names do not collide does not change.
- From *Synced folders* (the tree item, and the rows of the list shown when you open the heading),
  you cannot delete, move, cut or rename the synced folder itself (to prevent the sync from deleting
  or moving things on the cloud side too). You can copy (copy to the opposite pane, drag, and paste
  from "Copy to Clipboard"). Dragging copies without a modifier key. To delete or move the folder
  itself, operate from its actual location on the drive.
- When no sync app is installed, or the folder it registered no longer exists, the whole section is not
  shown.
- What is listed in the tree is read at startup. Right after installing an app, restart NextFiler
  (the list shown when you open *Synced folders* is read again each time).

## Services that work as they are

**For SharePoint / OneDrive / pCloud, you can sign in right away once the display is turned on.**
NextFiler uses connection details it has prepared, so no registration is needed on your side.

Register using the steps below only when you want to use an app set up by your own organization.

## Services that need you to register connection details

**For Google Drive and Box, you cannot sign in unless you prepare the connection details yourself.**
This is because, under the providers' terms, these services do not allow connection details to be
embedded in an app and distributed.

You register two values.

| Value | Where it is saved |
| --- | --- |
| Client ID | `config.toml` (it is an identifier that is fine to make public, so you write it as it is) |
| Client secret | **Enter it in the Settings dialog.** Do not write it in `config.toml` |

When you enter the client secret in the input field of *Network > Google Drive* / *Network > Box* in
the Settings dialog, it is saved in a file encrypted and tied to your Windows account.

**Dropbox also cannot be signed in to unless you register the App key of your own app.** This is
because NextFiler does not bundle connection details for Dropbox. Dropbox does not use a secret, so
the only value to register is the App key (`client_id`) (the steps are under "Dropbox" below). If you
try to sign in without registering it, a message prompting you to register appears.

---

## Steps by service

### SharePoint / OneDrive for Business (Microsoft 365)

You can sign in as it is. Do the following registration only when you use your own app set up by
your organization.

1. Open the [Azure portal](https://portal.azure.com/), then **Microsoft Entra ID > App registrations
   > New registration**.
2. Under "Supported account types", choose **any organizational directory plus personal Microsoft
   accounts** (multitenant).
3. For the **Redirect URI**, add "**Mobile and desktop applications**" as the platform and register
   `http://localhost`.
4. Under "Authentication", enable **Allow public client flows**
   (do not create a client secret).
5. Write the **Application (client) ID** shown under "Overview" in `config.toml`.

```toml
[sharepoint]
client_id = "(the ID you noted in step 5)"
enabled = true

[onedrive]
enabled = true
```

SharePoint and OneDrive for Business share one sign-in, which uses the values in `[sharepoint]`.
Keep `[onedrive] enabled = true`: it shows the OneDrive entry in the tree, which holds both OneDrive
(personal) and OneDrive for Business. Do not copy the organization's ID into `[onedrive].client_id`.
That value is used only to sign in to OneDrive (personal), and if the organization's app does not
allow personal accounts, you can no longer sign in to OneDrive (personal) with it.

To limit it to a specific organization, write `tenant_id` in `[sharepoint]`. If you do not write it,
it works in a state where you can sign in with any organization. The organization OneDrive for
Business belongs to is also decided by `[sharepoint].tenant_id`.

**After signing in, register the URL of the SharePoint site you use.** When you open "SharePoint" in
the tree on the left and there are 0 registered sites, the "Add SharePoint Site" dialog opens. Enter
the site's URL (`.sharepoint.com/sites/...`) and, if needed, a display name. To add or fix one later,
use the *Network* menu > "Manage Cloud Connections...".

### OneDrive (personal)

You can sign in as it is. Choose the *Network* menu > "Sign in to OneDrive (Personal)".

```toml
[onedrive]
enabled = true
```

### Google Drive

**Registration is required.**

1. Create a project in the [Google Cloud Console](https://console.cloud.google.com/) (an existing
   one will do).
2. Under "APIs & Services" > "Library", enable the **Google Drive API**.
3. Set up "APIs & Services" > "OAuth consent screen". For personal use, choose **External** as the
   User Type.
   - **Add `.../auth/drive`, `.../auth/userinfo.email` and `.../auth/userinfo.profile` to the
     scopes.** In particular, if you forget to add `.../auth/drive`, sign-in succeeds but the file
     list cannot be shown.
   - If the publishing status stays "Testing", **add your own Google account as a test user**. If you
     do not, sign-in is refused.
4. Under "Credentials" > "Create credentials" > "OAuth client ID", choose **Desktop app** as the
   "Application type" and create it.
5. Note the issued **client ID** and **client secret**.
6. Enter both under *Network > Google Drive* in NextFiler's Settings dialog and press "OK".
   **A restart is not needed.**

You can also write only the client ID in `config.toml`.

```toml
[google_drive]
client_id = "(the client ID from step 5).apps.googleusercontent.com"
enabled = true
```

### Dropbox

**Registration is required.**

1. Create an app in the [Dropbox App Console](https://www.dropbox.com/developers/apps).
2. Note the **App key** (the App secret is not used).
3. Register `http://localhost:48484` as the redirect URI (this number is fixed).
4. Under "Permissions", enable `files.content.read` / `files.content.write` /
   `files.metadata.read` / `sharing.read`.

```toml
[dropbox]
client_id = "(the App key)"
enabled = true
```

You can also register the App key by entering it in `dropbox.client_id` under *Advanced > All
Settings* in the Settings dialog. With either method, **it takes effect after NextFiler is
restarted**.

> If you do not write `client_id`, or leave it empty (`client_id = ""`), it is treated as not
> registered, and a message prompting you to register appears instead of signing in.

#### Opening a shared link

Paste a URL obtained with "Copy link" in Dropbox in a browser (such as `https://www.dropbox.com/scl/fo/...`)
into the address bar, and that folder opens. If you paste the link to a file, the folder containing
that file opens.

Only **shared links you created yourself** can be opened. A link made by someone else has no location
in your own Dropbox, so NextFiler says so and stops (open it in a browser).

> If you signed in before this version, the first time you open a shared link, "Your sign-in is no
> longer valid. Please sign in again." is shown. This is because the permissions needed to read
> shared links were added; once you sign in again it works.

### Box

**Registration is required.**

1. In the [Box Developer Console](https://app.box.com/developers/console), create a **Custom App**.
2. As the authentication method, choose **User Authentication (OAuth 2.0)** (JWT and client
   credentials cannot be used).
3. On the "Configuration" tab, set the following and save.
   - Add `http://localhost:48485` to **OAuth 2.0 Redirect URIs**.
     **This number is fixed.** Box requires the port number to match as well, so other numbers do not
     work.
   - Under **Application Scopes**, enable "Read all files and folders stored in Box" and "Write all
     files and folders stored in Box".
4. Note the **Client ID** and the **Client Secret**.
5. Enter both under *Network > Box* in NextFiler's Settings dialog and press "OK".
   **A restart is not needed.**

You can also write only the client ID in `config.toml`.

```toml
[box]
client_id = "(the client ID from step 4)"
enabled = true
```

> On a Box account managed by a company, the administrator's policy may not let you register a
> redirect URI of the `http://localhost` form. In that case, consult your administrator, or create the
> app with a personal developer account.

### pCloud

**No registration is needed.** NextFiler uses the connection details it has prepared.

1. Under *Network > Services* in the Settings dialog, check "pCloud" and press "OK".
   pCloud appears in the tree on the left.
2. Choose the *Network* menu > "Sign in to pCloud", or open pCloud in the tree.
3. A browser opens; sign in to pCloud and allow access. When the completion page appears, return to
   NextFiler.

```toml
[pcloud]
enabled = true
```

- Accounts in either the US or the EU data center are detected automatically and work (no setting is
  needed).
- The sign-in is expected to last about 1 year. When it expires (or is revoked on the pCloud side),
  "Your sign-in is no longer valid. Please sign in again." is shown, so sign in again.
- Port 48486 is used to wait for the sign-in. If another app is using it, you cannot sign in.
- Deleted files go into pCloud's trash. They cannot be restored from NextFiler, so restore them from
  pCloud's web interface.
- Encrypted folders (Crypto) and shared links are not supported.

---

## Where the connection information is saved

Both cloud sign-in data and the registration of network connection targets are saved not in
`config.toml` but under `%APPDATA%\nextfiler\`
([detailed list](installation.md#stored-on-the-pc-appdatanextfiler)).

- Passwords and access tokens are **encrypted and tied to your Windows account**.
  They cannot be decrypted even if you copy the files to another user or another PC.
- From the next launch on, the signed-in state is restored automatically.
- You sign out from the *Network* menu.
- Even if you carry the executable around on a USB stick or the like, **this part alone is not
  carried over.**

## Notes on setting up

- Values such as `YOUR_...` written in `config.toml.example` are **samples of how to write it**. If
  you remove the leading `#` and use them **as they are**, that string is sent as a real client ID
  and sign-in fails. Replace them with your own values.
- Do not write the client secret directly in `config.toml`. If you enter it from the Settings dialog,
  it is encrypted and saved.
- `config.toml` contains personal information. Check its contents before handing it to someone else.

If things do not work, see
[Troubleshooting](troubleshooting.md#i-cannot-sign-in-to-cloud-storage).
