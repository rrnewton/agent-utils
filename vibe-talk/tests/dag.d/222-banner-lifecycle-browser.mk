.PHONY: banner-lifecycle-browser
banner-lifecycle-browser:
	python3 tests/banner_lifecycle_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
