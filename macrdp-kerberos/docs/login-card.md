# Logging in to the Mac without its password

On Windows a Kerberos ticket for Remote Desktop also opens the desktop. macOS lets only the Mac account's password or a
smart card do that. So the server has a smart card of its own in software (`src/login_card`): a PIV card, which macOS
supports without another driver, in the virtual reader of [smart-card redirection](smart-card-redirection.md)
(`ifd-handler`). Behind the [front door](several-users.md) it works like this (`src/unlock.rs`):

1. The client logs on with Kerberos. It waits until step 3 is done, and is then passed on to its person's desktop, so it
   sees neither the login window nor the lock screen.
2. The front door puts that person's card into the reader, with a new PIN.
3. The server there types the PIN, and keeps the client's keys out meanwhile. macOS logs the person in, or unlocks the
   desktop. If the PIN didn't arrive whole, it is typed once more.
4. The card goes out after some seconds.

If something fails, within about 15 seconds the client is at the login window or the lock screen as before, and the
password works.

**State:** on macOS 27.3.1 it unlocks a desktop in about 3.5 seconds. From the login window, the Remote Desktop client of
Windows shows the desktop about 10 seconds after it connects, without connecting again.

## Turning it on

1. Install the reader, once for the Mac:

   ```
   packaging/install-ifd-handler.sh --no-usb
   ```

   macOS may ask you to allow it in System Settings > General > Login Items & Extensions.
2. Give each account its card. Do it at a desktop that is on the Mac's screen, because macOS asks for the PIN there. The
   command shows the PIN.

   ```
   sudo "/Applications/macOS RDP Server.app/Contents/MacOS/macrdp" --login-card pair <account>
   ```

   This also stops macOS from offering to pair unknown smart cards, or it would do that in everybody's desktop while a
   card is in.
3. macOS may ask for the password of the login keychain after the next login. It then opens with the card as well.

`--login-card unpair <account>` takes it back.

The card brings back a desktop that is running, locked or behind another person's. A new login, for example after a restart
or after logging out, takes the password of the Mac account at the login window: macOS doesn't unlock the account's keys at
a login with a card, and the first login to an account stops before the desktop then.

## Security

- Each account has a card with keys of its own, in `/Library/Application Support/macOS RDP Server/login-cards`, which
  only root can read. Whoever can read them can log in to these accounts, and open their login keychains.
- While the card is in, whoever knows its PIN can also use it for other things that macOS accepts it for, such as
  administrator rights. The PIN goes to the server at the login window, which runs as root, or to the one in the
  person's own account, so a malicious program in that account could catch it in these seconds.
- The front door types PINs only while the client is connected, and never into an open desktop. If the client leaves
  meanwhile, or doesn't get to the desktop within 10 seconds, the desktop is locked again.
- After a restart, FileVault still takes a password at the Mac itself.

## Trying the card by hand

It keeps the card of one test account in the reader until it is stopped, and shows its PIN. For everyone at the Mac who
knows the PIN, the card opens the account while it is there.

1. Install the reader:

   ```
   packaging/install-ifd-handler.sh --no-usb
   ```

   macOS may ask you to allow it in System Settings > General > Login Items & Extensions. Without `--no-usb` it is
   loaded when a USB device of your choice is plugged in, which is the way that Apple documents.
2. Put the card into the reader:

   ```
   sudo target/release/macrdp --login-card-trial <test account>
   ```
3. `system_profiler SPSmartCardsDataType` shows the reader and the card with its two certificates.
4. Log in as the test account with its password. macOS offers to pair the card there; accept with the PIN. **Refuse in
   every other account**, or the card opens that one.
5. Lock the screen, and unlock it with the PIN. Then log out, and log in with the PIN.
6. Take the card out with Ctrl-C. The login window wants the password again.

macOS has a switch that refuses smart cards while it believes the Mac is controlled remotely. If the PIN isn't accepted
over Remote Desktop but is at the Mac itself, that is the likely reason. See `ignoreArd` in Apple's
[guide](https://support.apple.com/guide/deployment/dep7b2ede1e3/web).

To undo it:

```
sudo target/release/macrdp --login-card unpair <test account>
packaging/install-ifd-handler.sh --uninstall
```
