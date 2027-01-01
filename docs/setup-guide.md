# Setup guide

[中文](setup-guide.zh.md)

This guide starts from nothing. At the end several people share one Mac with Windows' Remote Desktop Connection (mstsc). Each sees their own Mac desktop, one person at a time.

There are two ways to log on, and only one of them works at a time:

| | Domain accounts (at first) | Local logon |
|---|---|---|
| Needs | An on-premises Active Directory (AD) | No domain |
| People log on with | Their domain accounts, by Kerberos | The name of their Mac account and a remote password of their own, by NTLM |
| `mstsc /remoteGuard`, Windows Hello for Business | Yes | No |
| Security | Better | Weaker, see below |

If you have a domain, use its accounts. NTLM is an old protocol: whoever gets at the hashes of the passwords that the Mac keeps can log on with them, and weak passwords can be guessed. Microsoft also plans to [turn NTLM off by default in the next major version of Windows](https://techcommunity.microsoft.com/blog/windows-itpro-blog/retiring-ntlm-frequently-asked-questions/4550522). So with local logon, don't open port 3389 to the internet: use it in your own network or over a VPN. Nobody has tried local logon with the real mstsc yet.

Replace the names in the examples with your own:

| Example | What it is |
|---|---|
| `EXAMPLE.COM` | The domain |
| `mac.example.com` | The name of the Mac that clients connect to |
| `MAC-RDP` | The Mac's computer account in the domain |
| `ann@EXAMPLE.COM`, `ann` | A person's domain account and Mac account |

> **Work in progress.** So far this has only been in use on one Mac with macOS 27.3.1. Nobody has gone through a whole installation from nothing on a real Mac yet. For the first setup, make sure that someone can get to the Mac, or keep another way in.

## 1. What you need

**The Mac**

- macOS 14 or later. Touch with several fingers needs macOS 27.
- All of Xcode, not only its command line tools, and [Rust](https://rustup.rs).
- For the drivers (speaker, microphone, camera, passkeys, touch screen): a paid Apple Developer account and its certificate in the keychain, made in Xcode → Settings → Accounts. Without one, you sign with a certificate that you make yourself in 3.2.
- An administrator account, and a Mac account of their own for everyone who shares the Mac.
- Mains power, and a network cable if possible.

**The domain** (skip this and section 2 for local logon)

- An on-premises AD domain, and an account that may add computers to it. Entra ID without AD isn't enough.
- The Mac reaches ports 88, 389 and 464 of a domain controller, and uses the DNS server of the domain. macOS itself doesn't have to join.
- The clocks of the Mac and the domain controller differ by 5 minutes at most.

**The clients**

- Windows PCs. For domain accounts they also reach a domain controller.
- They reach TCP port 3389 of the Mac. UDP port 3389 is only for "Pictures over UDP", which is a trial and off at first.

## 2. DNS

In the DNS of the domain, add an A record for `mac.example.com` with the address of the Mac, which should be a fixed one. Add one for each other name that clients use, too.

The domain needs nothing else: the installation makes the Mac's computer account.

Local logon needs no DNS: people can also connect to the Mac's IP address.

## 3. Build on the Mac

There is nothing to download yet, so you build it yourself.

```bash
git clone https://github.com/misaka-20002/macos-rdp-server.git
```

```bash
cd macos-rdp-server
```

**3.1 An App ID of your own**

An App ID belongs to one developer team, so the repository has none, and you choose your own. Write it like a domain name backwards. Don't change it later, or macOS takes the app for another one and wants its permissions again:

```bash
echo com.example.macos-rdp-server > app-id
```

The drivers of the next step also need a capability: register this App ID under [Identifiers](https://developer.apple.com/account/resources/identifiers/list) on the developer site, with **HID Virtual Device** ticked. Xcode registers the rest by itself.

**3.2 The service, its drivers and the two apps**

```bash
server/trial.sh build
```

The drivers for the speaker, microphone, camera, passkeys and touch screen need a paid Apple Developer account. If signing them makes the build fail, build without them, as below.

**Without an Apple developer certificate**, make one of your own first. It is only for this Mac and has no name of a person on it. This way is new, and nobody has gone through it on a real Mac yet:

```bash
server/trial.sh certificate
```

When macOS asks whether `codesign` may use the key, type your login password and choose "Always Allow". Keep the certificate ("macOS RDP self-signed" in Keychain Access): only what it signed can update what it signed. Whoever can use its key can make programs that the service takes for its own.

Build without the drivers:

```bash
DRIVERS=0 server/trial.sh build
```

Then there is no microphone, camera or passkey, fingers act as the mouse, and the Mac's own speakers play too. Picture, keyboard, mouse, clipboard, drives, printers and sound work as well as with them.

**3.3 The drivers without a paid account**

Skip this if you have a paid account, or can do without the drivers. macOS loads these drivers only with a permission from Apple, unless you turn off its protections. It is your Mac and your choice, but it is a real one: malware that gets administrator rights can then change macOS itself, and some features, such as Apple Pay and iPhone apps, stop working. Other programs can also use the speaker and microphone driver as if they were this service.

**Nobody has gone through this with this project.** The steps come from other projects that load drivers of the same kinds ([DriverKit on macOS 26](https://github.com/userface800/userface800), [DriverKit on macOS 27](https://github.com/kirilltihonovskywork-hash/lan7500-macos), [a camera](https://github.com/CarGuo/iOS-Simulator-Camera-Extend)). For passkeys in macOS's own window, there is no example at all; browsers may still find the virtual security key, which comes with the touch screen.

You have to be **at the Mac** for this, not connected from elsewhere: it needs recovery and several restarts, and with FileVault on, someone types the password after each.

1. Shut down, hold the power button until the startup options appear, and choose Options. Open Startup Security Utility from the Utilities menu, choose "Reduced Security" and allow user management of kernel extensions. Then open Terminal from the same menu, run this and restart:

   ```bash
   csrutil disable
   ```

2. See whether there are boot arguments already. If so, keep them, in the same quotes as the new one:

   ```bash
   nvram boot-args
   ```

   ```bash
   sudo nvram boot-args="-arm64e_preview_abi"
   ```

   Restart.

3. Let macOS take drivers that Apple hasn't checked. One of the projects says that this has to be done again after each restart:

   ```bash
   sudo systemextensionsctl developer on
   ```

4. Make the certificate as in 3.2, and build with the drivers:

   ```bash
   DRIVERS=1 server/trial.sh build
   ```

   With the script of a release, it is `SELF_SIGNED=1 DRIVERS=1 bash get.sh`.

5. Install as in section 4, turn on the drivers in the Admin Console and allow them in System Settings. They should be `[activated enabled]` here:

   ```bash
   systemextensionsctl list
   ```

If the camera works but the speaker and microphone don't, the projects disagree about the boot argument: the one for macOS 27 uses `amfi_get_out_of_my_way=0x1`, which turns off the checks of permissions in all of macOS, and the one for macOS 26 says that drivers don't start with it. Try it only if the first one doesn't work, and in its place.

**Only the touch screen** needs less: step 1, and then build with `DRIVERS=0 VIRTUAL_HID=1 server/trial.sh build`.

**To go back**, keep this order, or the desktop part doesn't start any more: turn off the drivers in the Admin Console, build with `DRIVERS=0` and update. Then run `sudo systemextensionsctl developer off` and `sudo nvram -d boot-args` (or set what was there before), and in recovery run `csrutil enable` and choose "Full Security" again.

The installation refuses a build with these drivers while System Integrity Protection is fully on.

## 4. Install on the Mac

Open the Admin Console:

```bash
open "server/target/main-service/macOS RDP Admin Console.app"
```

**4.1 Fill it in, choose the logon and install**

First "Service" on the left:

| Field | What to put there |
|---|---|
| Names for clients | `mac.example.com`. Separate several names with commas |
| Port | `3389` |
| Domain controller | Usually nothing: DNS finds it. Otherwise the name of one |
| Disconnect when idle for, Longest connection | No limit at first. There is a warning 2 minutes before, and programs keep running afterwards |

Then choose how people log on, under "Logon".

**Local logon:** turn on the switch "Local logon", click "Install…", enter the password of an administrator of the Mac, and go on with 4.2.

**Domain accounts:** leave the switch off, and fill these in:

| Field | What to put there |
|---|---|
| The Mac's name, Domain | `mac.example.com`, `EXAMPLE.COM` |
| Account | A new account in the domain, with up to 15 characters, such as `MAC-RDP` |
| Domain administrator, Password | An account that may add computers to the domain. It is used once and not kept |

Click "Join and Install…" and enter the password of an administrator of the Mac. If macOS asks whether to accept network connections, choose "Allow".

> To keep the domain administrator's password off the Mac, open the line below and click "Make the Command". Run the command in PowerShell as an administrator on a domain controller, and click "Install…" right after that.

The Mac looks after the password of this account and changes it every 30 days. After you add more names for clients, click "Apply…" and then "Join Again…".

**To change to the other logon later**, use the same switch. Join the domain, or give yourself a remote password first, as it says there, and click "Change to This Logon…". Everyone is disconnected, and the logon from before stops working. If nobody gets to a desktop with the new one within 10 minutes, the old one comes back by itself.

**4.2 Permissions**

In System Settings → Privacy & Security, turn this service on in both of these. The list calls it **macOS RDP**, or still macOS RDP Setup, macOS RDP Server or Session Agent if an older version was installed before:

- **Screen & System Audio Recording**
- **Accessibility**. It is called Device Control & Data Access in macOS 27.0 to 27.2, and System & App Protection Override from 27.3

Once for each Mac is enough, for all accounts. Then click "Check Again" at the top right of the Admin Console.

**4.3 Speaker, microphone, camera and passkeys (optional)**

The installation puts two apps into `/Applications`: **macOS RDP Admin Console** for administrators, and **macOS RDP** for everyone. From now on open them there. Under "Devices" in the Admin Console, click "Install…" for the speaker and microphone and for the camera, and allow them in System Settings when macOS asks. Passkeys are turned on in System Settings → General → AutoFill & Passwords, once in each account.

## 5. Let people connect

**5.1 Mac accounts**

Make an account for each person in System Settings → Users & Groups. A standard account will do. Only people who use the client's printers have to be administrators.

Don't use the user ID of a deleted account again: we saw the first login to such an account stop at an empty desktop. If need be, choose an ID yourself that was never used:

```bash
sudo sysadminctl -addUser ann -fullName "Ann" -UID 510 -password -
```

**5.2 Their domain accounts, or remote passwords**

Under "Users" in the Admin Console, choose the Mac account `ann`, enter the domain account `ann@EXAMPLE.COM` and click "Add…".

With local logon, give `ann` a **remote password** there instead, and click "Set Password…". It is only for remote logons, has 12 characters or more, can't be the Mac's password, and works at once. Or in the Terminal:

```bash
sudo "/Library/Application Support/macrdp-main-service/service.sh" password ann
```

> A Mac account with Platform SSO belongs to its domain account by itself. **Administrators among them can connect without being added.** Once you add a domain account for that Mac account here, only the added ones count, and the one from Platform SSO no longer does.

**5.3 Shortcuts (up to each person)**

Each person opens `/Applications/macOS RDP.app` on their own desktop and chooses which Windows shortcuts work, and which way the wheel turns. It counts only for their account, at once, and needs no administrator. At first, Ctrl+C, Ctrl+V and the like act as ⌘C and ⌘V, and shortcuts such as Win+E are on.

**5.4 Login cards (recommended)**

macOS wants the Mac's password to unlock a desktop: a domain account isn't enough. A login card is a smart card in software that does this step for its person.

Click "Make Card…" next to the account under "Users" in the Admin Console. A PIN shows at the bottom of the window. Type it when macOS asks for a PIN, which it only does on the desktop that is on the Mac's screen. The first time, this also installs the reader.

The keys of the cards are in a folder that only root can read. Whoever can read them can log in to these Mac accounts.

**5.5 The first login**

At their first connection, and after the Mac was restarted or they logged out, people type the Mac's password once at its login window. The card only brings back a desktop that is running. A new account shows macOS's Setup Assistant first.

macOS may ask at the login window whether the screen may be recorded. Choose "Allow".

## 6. Check

There should be no red cross under "Status" and "Users" in the Admin Console. In the Terminal:

```bash
server/trial.sh check
```

A yellow sign doesn't keep anyone from connecting. It says, for example, that FileVault is on or that the Mac goes to sleep ("Fix…" turns that off).

## 7. Connect from Windows

1. Open Remote Desktop Connection (`mstsc`) and enter `mac.example.com`. With domain accounts, **use the name, not the IP address**: Kerberos goes by names.
2. Tick the devices to use under Show Options → Local Resources:

| To use | Where | In an `.rdp` file |
|---|---|---|
| Clipboard, and copying files | Clipboard | `redirectclipboard:i:1` |
| Drives | More → Drives | `drivestoredirect:s:*` |
| Printers | Printers | `redirectprinters:i:1` |
| Microphone | Remote audio → Settings → Record from this computer | `audiocapturemode:i:1` |
| Camera | More → Video capture devices | `camerastoredirect:s:*` |
| Passkeys and security keys | More → WebAuthn | `redirectwebauthn:i:1` |

For USB sticks that are plugged in later, also tick "Drives that I plug in later" under Drives.

With several monitors, tick "Use all my monitors for the remote session" under Display (`use multimon:i:1`): the Mac then has a display for each of them.

3. Click "Connect". With local logon, enter the name of the Mac account and the remote password. If Windows says that it can't use saved credentials, type them each time.

   With domain accounts, log on with the domain account. Some Windows PCs don't use Kerberos this way, and the logon is refused. Use the command below then.

Only with domain accounts: to use the account that is logged on to Windows, also with Windows Hello for Business, and type no password. This always uses Kerberos:

```bat
mstsc /remoteGuard /v:mac.example.com
```

The Mac's certificate is self-signed. If there is a warning about it at the first connection, compare the fingerprint before you accept. The Mac shows it with:

```bash
sudo openssl x509 -noout -fingerprint -sha256 -in "/Library/Application Support/macrdp-main-service/private/cert/cert.pem"
```

## 8. Everyday use

- **To leave**, just close the window. The desktop locks at once, and the programs go on running.
- **If another person uses the Mac**, a page says so, and you can ask them for it. They have 30 seconds, and no answer is a yes. Their programs go on running.
- **To update**, quit the Admin Console, run `git pull`, build again as in 3.2, open the Admin Console from the build folder as in step 4 and click "Update…". Everyone is disconnected. The port, names, computer account, certificate and list of people stay. Somebody has to get to a desktop within 10 minutes of the update, or the version and settings from before come back by themselves; see `/Library/Logs/macrdp-main-service/update.log`.
- **Restarting the Mac:** with FileVault on, someone has to type a password at the Mac itself before anyone can connect again. Don't restart it when nobody is there, and mind automatic updates.
- **To stop someone from connecting**, click "Remove…" next to the account under "Users" in the Admin Console. Its login card goes too; the Mac account and its files stay. It counts from the next connection. To disconnect someone who is connected right now, also click "Apply…". There is no such button while only one person can connect.

  An administrator whom Platform SSO links to a domain account can connect without the list: turn the account off, or make it a standard one.

## 9. When something doesn't work

Look at "Status" and "Users" in the Admin Console first. They say what is wrong and what to do.

| What you see | What it may be |
|---|---|
| The client doesn't find the Mac | The DNS record; the Mac sleeps; it was restarted and nobody typed the FileVault password; a firewall blocks port 3389 |
| With local logon, the logon is refused | The name is that of the Mac account, and the password is the remote one, not the Mac's. After 5 wrong ones an address waits 30 seconds, and longer after each more, up to 15 minutes. Until then its connections end at once |
| With domain accounts, the logon is refused, or asks for the password again and again | The client doesn't use Kerberos: use `mstsc /remoteGuard`, see step 7; you used the IP address; the name isn't in "Names for clients", or the Mac didn't join again after it was added; the client doesn't reach a domain controller; the client still has an old ticket (run `klist purge` on Windows) |
| "No domain controller … answers" in the check | The Mac doesn't use the DNS server of the domain, or doesn't reach port 88. You can also name one under "Domain controller" |
| "The domain … refuses this Mac's computer account" | The account was deleted, turned off or given another password, or the Mac was restored from a backup. Click "Join Again…" |
| The name "doesn't belong to" the computer account | Another account of the domain has the name. If it isn't used any more, click "Join Again…" and choose to take the names |
| The clock is off by more than 5 minutes | Have it set automatically in System Settings → General → Date & Time |
| "You can't use this Mac" | There is no Mac account for this person, or it may not log on remotely: see 5.2 |
| The Mac's password is needed each time | There is no login card or no reader: see 5.4 |
| No picture, or no input | A permission is missing: see 4.2. A big update of macOS may want them again |

The logs are in `/Library/Logs/macrdp-main-service/`, with times in UTC:

| File | What is in it |
|---|---|
| `connection.log` | Connections and logons |
| `manager.log` | Who uses the Mac, changes between people, unlocking |
| `agent-<user ID>.log` | That person's desktop. `agent-0.log` is the login window |

> The logs have names of accounts and hosts in them, and maybe logon tickets. Take those out before you post anything in public.

## 10. Removing it

First take back each person's login card:

```bash
sudo "/Library/Application Support/macrdp-main-service/manager" card unpair ann
```

Then click "Remove…" under "Service" in the Admin Console, which also removes the drivers, and at last remove the reader:

```bash
macrdp-kerberos/packaging/install-ifd-handler.sh --uninstall
```

The logs stay. If the Mac isn't used any more, also delete the computer account `MAC-RDP` in the domain.

## See also

- [properties of RDP files](https://learn.microsoft.com/en-us/azure/virtual-desktop/rdp-properties)
- How the service is built: [server/README.md](../server/README.md)
