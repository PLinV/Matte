# 0058: Following the TV over HDMI-CEC

**Decision.** The box follows what the TV does on the CEC bus, besides
taking its remote's keys (decision 0018):

- **The TV turns off.** On `<Standby>`, the box goes to sleep: what plays
  pauses and the screen goes off, as with Power > Sleep, without sending
  the TV a standby of its own. Waking then wakes the TV too (One Touch
  Play), as after Power > Sleep. Settings > Display > Advanced has a switch,
  Sleep when the TV turns off, on by default.
- **The TV switches to another input.** When another device becomes the
  active source (`<Active Source>`, or the TV's `<Routing Change>`) while
  we were the one selected, what plays pauses, with its controls, so
  nothing runs on unseen. Not a setting.
- **The TV switches to us.** `<Set Stream Path>` to our address wakes the
  box if it sleeps (it already announced itself Active Source).
- **Our power state.** The shell tells cecd when the box sleeps and wakes
  (`CecRequest::Power`); `<Report Power Status>` says standby while the
  screen is off, instead of always on.
- **Holds.** Remote keys go to the shell with their release, as evdev
  keys do, so holding Home opens Quick settings and holding OK on an app
  tile opens its options from the TV's remote too (decisions 0023, 0025),
  and arrows and seeking repeat while held.

**Why.** Turning the TV off with its remote is how most people stop
watching; the box went on playing to a dark screen. Switching to a
console the same way left a film running. The TV asks devices whether
they are on, and we answered "on" while asleep.

**Releases.** A TV repeats `<User Control Pressed>` every 200 to 500 ms
while a key is held and sends `<User Control Released>` when it goes up
(HDMI 1.4b CEC 13.13.3). A key neither repeated nor released within the
Follower Safety Timeout (550 ms) is taken as up. Some TVs never send
`<User Control Released>`: until the TV has sent one, cecd sends each press
with its release at once, as before, or every tap of Home would be a hold.
Only OK's and Home's releases go to the shell, and repeats only for the
actions that repeat (`Action::repeats`), as from evdev.

**Not done here.** The rest of issue #130: asking the TV whether it is on,
`<Inactive Source>`, discovering the other devices, the audio system's
volume level, deck status, menu language, more keys.
