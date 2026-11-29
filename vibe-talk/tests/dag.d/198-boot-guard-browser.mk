.PHONY: boot-guard-browser
# `#2569` in a real Chromium at 393x852 by touch and 1280x800, light and dark: a start act forced to throw still
# leaves the sign-in screen up with one plain sentence in the error panel. Pass WEB_ROOT=dir to run it against
# another copy of the page (main before the change is left with no screen) and SHOTS=dir for the four stills.
boot-guard-browser:
	python3 tests/boot_guard_browser.py $(if $(WEB_ROOT),--web-root $(WEB_ROOT)) $(if $(SHOTS),--screenshots $(SHOTS))
