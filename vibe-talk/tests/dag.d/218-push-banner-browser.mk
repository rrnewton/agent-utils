.PHONY: push-banner-browser
push-banner-browser:
	python3 tests/push_banner_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
