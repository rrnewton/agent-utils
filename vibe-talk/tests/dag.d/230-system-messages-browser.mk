.PHONY: system-messages-browser
system-messages-browser:
	python3 tests/system_messages_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
