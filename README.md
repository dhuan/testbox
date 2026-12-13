# testbox

A fast test runner that works out of the box. Zero dependencies.

* Tests are written in Lua (but you don't need Lua installed on your system)
* Batteries included for API testing

```sh
$ testbox - <<EOF
test("just a test", function()
    expect_equal(2, 1 + 1)
end)

test("this will fail!", function()
    expect_equal(1, 2)
end)
EOF

# Prints out:

✅ just a test
❌ this will fail!
Not equal!
Left:  1
Right: 2
```

## Installation

If you have cargo/rust on your system:

```sh
$ cargo install testbox

...

$ testbox --version
```

Otherwise you can just download the compiled executable from the [releases page](https://github.com/dhuan/testbox/releases).

## Examples

### Run your API server and fetch

```sh
$ testbox - <<EOF
test("API test: get users", function()
    exec_bg("cd path/to/my/app ; npm run dev", {
        wait = function(stdout, stderr)
            return string.match(stdout, "Server is ready") ~= nil
        end
    })

    local response = fetch({
        url = "http://localhost:3000/api/users",
        method = "GET",
    })

    expect_equal(response.json.users[1].email, "someuser@example.com")
end)
EOF
```

### Test command-line tools

```sh
testbox - <<EOF
test("uppercase text with awk", function()
    expect_equal(
        exec([[echo foobar | awk '{print toupper($0)}']]).output,
        "FOOBAR",
    )
end)
EOF
```

### Preludes that supply utilities

Use the `-p` or `--prelude` to insert a lua file that is executed before the
test scripts.

```sh
TMP=$(mktemp)

cat <<EOF > ${TMP}
function sum(a, b)
    return a + b
end
EOF

testbox -p "${TMP}" - <<EOF
test("summing numbers", function()
    expect_equal(
        sum(1, 2),
        3,
    )
end)
EOF
```

Multiple prelude files is also supported - the `-p` flag can be used multiple
times for different files.

### Run a hook after each test

Register a hook in a test file or share it across files with a prelude.

```lua
-- hooks.lua
testbox.after_each(function(test_case)
    if not test_case.passed then
        print("Failed: " .. table.concat(test_case.path, " > "))
    end
end)
```

```sh
testbox -p hooks.lua api_tests.lua cli_tests.lua
```

The hook runs for nested tests as they finish. Check `#test_case.path == 1`
to run your hook logic only for top-level tests. The
[Testbox library reference](docs/lib.rst) describes the callback and cleanup order.

### Unsafe Lua libraries and modules

By default, testbox uses Lua's safe mode, which prevents loading unsafe standard libraries and native C modules. Pass `--unsafe-lua` to allow them:

```sh
testbox --unsafe-lua my_test.lua
```

Only use this option with scripts and modules you trust.

## Test Library

The examples above use helper functions such as *exec_bg* and *fetch*. These
functions are part of the Testbox Library, [which you can learn more about here.](docs/lib.rst)

## License

[MIT](LICENSE)
