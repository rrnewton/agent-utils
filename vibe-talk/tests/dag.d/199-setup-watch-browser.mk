.PHONY: setup-watch-browser
# `#2569`: a walk's setup against a page whose script never arrives or throws fails naming the failed request or the
# page error. Pass WEB_ROOT=dir to run it against another copy of the page.
setup-watch-browser:
	python3 tests/setup_watch_browser.py $(if $(WEB_ROOT),--web-root $(WEB_ROOT))
