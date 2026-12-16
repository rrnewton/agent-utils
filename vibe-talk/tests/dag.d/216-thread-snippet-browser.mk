.PHONY: thread-snippet-browser
thread-snippet-browser:
	python3 tests/thread_snippet_browser.py $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
