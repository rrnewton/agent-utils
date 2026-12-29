.PHONY: thread-list-heading-browser
# `#3508 mobile-thread-list-blank` in real Chromium: the bucket room above "Thread list"
# is the rows the panel actually took, a scrolled card keeps its place when the counts
# wrap that panel either way, and the heading is one line packed, two at most
# unpacked. Pass
# WEB_ROOT=dir for another copy of the page, SCREENSHOTS=dir to keep the stills.
thread-list-heading-browser:
	python3 tests/thread_list_heading_browser.py $(if $(WEB_ROOT),--web-root $(WEB_ROOT)) $(if $(SCREENSHOTS),--screenshots $(SCREENSHOTS))
