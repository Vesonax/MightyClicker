# UI regression checks

Run `cargo test --locked --workspace` first. The following manual checks use a separate settings file so the normal profile stays intact. Close MightyClicker from the tray, then run these PowerShell commands in the repository root.

```powershell
cargo build --locked --release -p mightyclicker
Copy-Item config/default.toml target/ui-check.toml
.\target\release\MightyClicker.exe --config target/ui-check.toml
```

## Editing without the game

1. Leave Roblox closed or in the background. Keep the master switch off and turn off Key bindings.
2. Click the third input key and press Q. The row should now read Q → 7. Click 7 and press 8. Check Q → 8 in the window and in the file after one second.
3. Press Add and quickly press A then 9. There should be exactly one new row. Pressing another key must leave the row unchanged.
4. Try replacing Q with E, then with F2. Both conflicts should leave the existing rows intact. Try Esc and switching to another window during capture.
5. Change the toggle key, enable the tool with the game in the background, and edit another binding while paused. Check the tray tooltip and overlay for the new toggle key.
6. Switch to RU. Reopen the app with the same file. Check language and bindings, open diagnostics, and check the tray menu.

## Rate fields

1. Click the CPS number, type 321 and press Enter. Type 47 in Q/s and click outside. Check both sliders and the saved values.
2. Enter another speed and press Esc. Clear the field and press Enter. Both actions should keep the last saved value.
3. Enter 0 and 1345. Expect 1 and 1000. Verify the step buttons, slider and Unlimited switch in each row.
4. Switch Unlimited off and check that the previous rate returns. Restart and verify both rates.

## Layout and overlay

- Compare a narrow window with an 850-pixel-wide window at 100% scaling. The cards should reflow, labels and switches should share a center line, and the footer should stay accessible while scrolling.
- Move the game between screens. The indicator should follow the game, including when the editor is on another display. Compare with the game closed and the editor on the secondary display.
- At 100% scaling the indicator should be 136 × 36 pixels, inset 5 pixels from the right and bottom edges of the work area. Check again with different display scale factors.
- Check all three colors. Click the indicator and confirm the foreground window stays the same. Minimize to the tray and restore. Turn the overlay off, restart and verify that it stays hidden.

The separate `mc-test-stand` suite drives the pointer and keyboard and switches foreground windows. Use it on an idle desktop.
