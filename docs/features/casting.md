# Casting

AMuseic can cast audio to compatible speakers and TVs on your local network.

## Supported protocols

- **Google Cast (Chromecast)**
- **AirPlay**
- **DLNA / UPnP**

## Connect to a device

1. Click the **Cast** button in the player bar to open **Speakers & TVs**.
2. AMuseic scans your local network for available devices. Click **Refresh** if
   your device does not appear immediately.
3. Select a device to connect and start streaming.

While connected, you can control playback, seek, and adjust device volume or
mute directly from AMuseic. Disconnect from the **Speakers & TVs** picker to
return playback to your computer.

## Continue on iPhone

Move the current song, position and queue to Apple Music on your iPhone.
AMuseic introduces this once after you sign in.

1. Open **Speakers & TVs** and turn on **Continue on iPhone**.
2. On a Mac, click **Add Shortcut** and confirm in the Shortcuts app. iCloud
   syncs it to your iPhone. On Windows and Linux, open the link shown under the
   switch on your iPhone, then paste the address shown below it when asked.
3. Run the shortcut. AMuseic pauses and the iPhone plays from the same position.

Up to 100 songs are moved. If the queue contains a song you uploaded, every song
is looked up in the iPhone's library, so Apple Music songs that are not in your
library are skipped. The shortcut lists the songs it could not find.

If the shortcut can't connect to a Windows computer, see
[The iPhone can't connect to AMuseic on Windows](../troubleshooting.md#the-iphone-cant-connect-to-amuseic-on-windows).

While the switch is on, AMuseic listens on port 47811. Anyone on your network who
has the address can read the queue, pause playback and play songs, so keep it
private.

## Continue on AMuseic

Move the current song, position and queue from Apple Music on your iPhone to
AMuseic. Adding this shortcut needs a Mac for now.

1. Open **Speakers & TVs** and turn on **Continue on iPhone**. Both shortcuts use
   the same switch.
2. Click **Add "Continue on AMuseic"** and confirm in the Shortcuts app. iCloud
   syncs it to your iPhone.
3. Keep AMuseic open and run the shortcut. The first song starts in AMuseic, and
   the others are added while the shortcut runs.

Shortcuts can't read the queue, so this one skips through it, which takes a few
seconds per song. The iPhone is muted while it does this, and loses its place in the
queue. If you cancel the shortcut or it loses the connection to AMuseic, turn the
volume back up yourself. Up to 25 songs are moved, and the transfer ends early at a
song that is in the queue twice.

Songs are matched by title, artist, album and duration, first in your library and
then in Apple Music. The shortcut lists the songs it could not find. If you play
something else in AMuseic during the transfer, the transfer stops.

`scripts/build-handoff-shortcut.py` builds both shortcuts.

## Requirements

- Your computer and the target device must be on the same local network (LAN).
- Local firewall rules must allow device discovery (mDNS / SSDP) and incoming
  connections to AMuseic's local cast audio server.
