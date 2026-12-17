/* global setup, add_result_callback, add_completion_callback */

/*
 * Ferrite's testharness.js report script. The WPT runner serves it for
 * `/resources/testharnessreport.js` in place of WPT's own stub (see
 * tests/src/paths.rs); the files under tests/data/wpt are never modified.
 *
 * It only uses the documented API of testharness.js
 * (https://web-platform-tests.org/writing-tests/testharness-api.html):
 *
 * - `setup({output: false})` keeps the harness from building its result
 *   table in the page: the runner reads the results, nobody looks at the
 *   page, and the table would exercise the engine for nothing.
 * - `add_result_callback` collects each test's result as it finishes, so
 *   that a run that never completes still reports what did.
 * - `add_completion_callback` receives every test and the harness status
 *   when the file is done.
 *
 * The results are kept in one non-enumerable property of the window; the
 * runner reads them as JSON with `HeadlessPage::evaluate_to_string`:
 * `done()` is true after completion, `json()` is
 * `{"status": harness status code or null, "message": ..., "tests": [...]}`
 * with the numeric status codes of testharness.js (Test: 0 PASS, 1 FAIL,
 * 2 TIMEOUT, 3 NOTRUN, 4 PRECONDITION_FAILED; harness: 0 OK, 1 ERROR,
 * 2 TIMEOUT, 3 PRECONDITION_FAILED).
 */
(function () {
    "use strict";

    var KEY = "__ferrite_wpt_report_6f1c2d__";
    var MAX_TEXT = 1000;
    var finished = [];
    var completion = null;

    // A string cut to MAX_TEXT code units with unpaired surrogates replaced,
    // so that the JSON is always well formed.
    function clean(value) {
        var s = String(value);
        if (s.length > MAX_TEXT) {
            s = s.slice(0, MAX_TEXT);
        }
        var out = "";
        for (var i = 0; i < s.length; i++) {
            var c = s.charCodeAt(i);
            if (c >= 0xD800 && c <= 0xDBFF) {
                var d = i + 1 < s.length ? s.charCodeAt(i + 1) : 0;
                if (d >= 0xDC00 && d <= 0xDFFF) {
                    out += s.charAt(i) + s.charAt(i + 1);
                    i++;
                } else {
                    out += "�";
                }
            } else if (c >= 0xDC00 && c <= 0xDFFF) {
                out += "�";
            } else {
                out += s.charAt(i);
            }
        }
        return out;
    }

    function entry(test) {
        return {
            name: clean(test.name),
            status: test.status,
            message: test.message === null || test.message === undefined ? null : clean(test.message)
        };
    }

    setup({output: false});

    add_result_callback(function (test) {
        finished.push(entry(test));
    });

    add_completion_callback(function (tests, harness_status) {
        var all = [];
        for (var i = 0; i < tests.length; i++) {
            all.push(entry(tests[i]));
        }
        completion = {
            status: harness_status.status,
            message: harness_status.message === null || harness_status.message === undefined
                ? null : clean(harness_status.message),
            tests: all
        };
    });

    Object.defineProperty(window, KEY, {
        value: {
            done: function () {
                return completion !== null;
            },
            json: function () {
                return JSON.stringify(completion !== null ? completion : {
                    status: null,
                    message: null,
                    tests: finished
                });
            }
        }
    });
})();
