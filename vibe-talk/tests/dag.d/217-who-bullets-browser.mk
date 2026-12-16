.PHONY: who-bullets-browser
who-bullets-browser:
	python3 tests/who_bullets_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
