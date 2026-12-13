--[[ EXPECTED OUTPUT
📁 exec_wrap.lua
✅ exec_wrap accepts fixed command and stdin strings
✅ exec_wrap passes the argument to both input callbacks
✅ exec_wrap sends no input when stdin is omitted or returns nil
✅ exec_wrap passes failed command results to output
✅ exec_wrap passes process errors to output
✅ exec_wrap validates the options at creation
✅ exec_wrap validates callback results before execution
END EXPECTED OUTPUT --]]

test("exec_wrap accepts fixed command and stdin strings", function()
    local wrapped = exec_wrap({ command = "cat", stdin = "hello\n" })

    expect_equal(wrapped(), { stdout = "hello", stderr = "", status = 0 })
end)

test("exec_wrap passes the argument to both input callbacks", function()
    local wrapped = exec_wrap({
        command = function(arg)
            return arg.uppercase and "tr '[:lower:]' '[:upper:]'" or "cat"
        end,
        stdin = function(arg)
            return json_encode(arg.value)
        end,
        output = function(result)
            assert(result.status == 0, result.error or result.stderr)
            return result.stdout
        end,
    })

    expect_equal(wrapped({ uppercase = false, value = { foo = "bar" } }), [[{"foo":"bar"}]])
    expect_equal(wrapped({ uppercase = true, value = { foo = "bar" } }), [[{"FOO":"BAR"}]])
end)

test("exec_wrap sends no input when stdin is omitted or returns nil", function()
    local without_stdin = exec_wrap({ command = "cat" })
    local optional_stdin = exec_wrap({
        command = "cat",
        stdin = function(arg)
            return arg
        end,
    })

    expect_equal(without_stdin(), { stdout = "", stderr = "", status = 0 })
    expect_equal(optional_stdin(), without_stdin())
    expect_equal(optional_stdin("hello").stdout, "hello")
end)

test("exec_wrap passes failed command results to output", function()
    local wrapped = exec_wrap({
        command = [[printf 'partial\n'; printf 'failed\n' >&2; exit 7]],
        output = function(result)
            return result.status, result.stderr, result.stdout
        end,
    })

    local status, stderr, stdout = wrapped()
    expect_equal({ status, stderr, stdout }, { 7, "failed", "partial" })
end)

test("exec_wrap passes process errors to output", function()
    local wrapped = exec_wrap({
        command = "true\0",
        output = function(result)
            expect_equal(result.status, nil)
            return type(result.error)
        end,
    })

    expect_equal(wrapped(), "string")
end)

local function expect_error(callback, message)
    local ok, err = pcall(callback)
    expect_equal(ok, false)
    expect_equal(tostring(err):find(message, 1, true) ~= nil, true)
end

test("exec_wrap validates the options at creation", function()
    expect_error(function()
        exec_wrap({})
    end, "exec_wrap command must be a string or a function")

    expect_error(function()
        exec_wrap({ command = "cat", stdin = 42 })
    end, "exec_wrap stdin must be a string, a function, or nil")

    expect_error(function()
        exec_wrap({ command = "cat", output = {} })
    end, "exec_wrap output must be a function or nil")
end)

test("exec_wrap validates callback results before execution", function()
    local invalid_command = exec_wrap({
        command = function()
            return nil
        end,
    })
    local invalid_stdin = exec_wrap({
        command = "cat",
        stdin = function()
            return 42
        end,
    })

    expect_error(invalid_command, "exec_wrap command callback must return a string")
    expect_error(invalid_stdin, "exec_wrap stdin callback must return a string or nil")
end)
