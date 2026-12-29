# Logging in to the Mac without its password

**An experiment.** The card works in tests on Linux. Whether macOS takes it at its login window is still to be tried.

On Windows a Kerberos ticket for Remote Desktop also opens the desktop. macOS lets only the Mac account's password or a
smart card do that. So the server has a smart card of its own in software (`src/login_card`): a PIV card, which macOS
supports without another driver, in the virtual reader of [smart-card redirection](smart-card-redirection.md)
(`ifd-handler`). It is to be in the reader only while someone who logged on with Kerberos logs in to their account,
with a new PIN each time that the server types in.

Each Mac account has a card with keys of its own, in `/Library/Application Support/macOS RDP Server/login-cards`, which
only root can read. Whoever can read them can log in to these accounts. A card opens an account only after macOS has
paired the two. The account's password goes on working.

## The trial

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
sudo sc_auth unpair -u <test account>
packaging/install-ifd-handler.sh --uninstall
sudo rm -r "/Library/Application Support/macOS RDP Server/login-cards"
```
