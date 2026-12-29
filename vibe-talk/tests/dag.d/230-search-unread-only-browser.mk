.PHONY: search-unread-only-browser
search-unread-only-browser:
	python3 tests/search_unread_only_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
