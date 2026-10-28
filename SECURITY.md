# Reporting a Security Issue

## How to report

When you find a security problem in NextFiler, **do not write it in a public Issue**. Use GitHub's
private reporting feature.

1. Open the [Security](https://github.com/kodamanaoki/nextfiler/security) tab of the repository.
2. From "Report a vulnerability", describe the problem, the steps to reproduce it, and the range you
   think it affects, and send it.

The contents of a report are kept private until a fixed version is published. Because this project
is maintained by one person, no time frame for a reply or a fix can be promised, but every report
received will be read.

## Scope

Fixes are made for the **latest release**. No fixed versions are issued for older versions.

Reports of problems like the following are especially welcome.

- Saved credentials (passwords, private key passphrases, access tokens, and so on) leak, or can be
  read by other users.
- The verification of the identity of a connection target (SFTP host keys, FTPS / WebDAV (HTTPS)
  certificates) can be bypassed.
- A crafted file name, archive or server response causes writing to an unintended location,
  running an unintended program, or the like.

Vulnerabilities in cloud storage or servers on the network (the services and server software
themselves) should be reported to their respective providers.

## How credentials are stored

For reference, this is how NextFiler stores credentials.

- Connection passwords, key passphrases, cloud access tokens, and the client secrets that users
  register themselves (Google Drive / Box) are saved in `%APPDATA%\nextfiler\`,
  **encrypted and tied to your Windows account (DPAPI)**.
  For details, see [the "Stored on the PC" section of Installation and launch](docs/user/installation.md#stored-on-the-pc-appdatanextfiler) and
  the developer-facing [common abstraction for credentials](docs/dev/specs/auth/credentials.md).
- Only the **identifiers that are fine to make public**, obtained by registering with the cloud
  services, are embedded in the executable. No secret values are embedded.
