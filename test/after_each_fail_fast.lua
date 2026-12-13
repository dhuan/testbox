--[[ EXPECTED OUTPUT
📁 after_each_fail_fast.lua
⌛ parent
child hook 2
  ❌ child
  Not equal!
  Left:  "body error"
  Right: "expected body result"
  after_each hook 1 failed:
  Not equal!
  Left:  "hook error"
  Right: "expected hook result"
parent hook 2
❌ parent
END EXPECTED OUTPUT --]]

-- OPTIONS: --fail-fast
-- EXIT CODE: 1

local function start_process()
    local process = exec_bg([[printf '%s\n' "$$"; exec sleep 60]], {
        wait = function(stdout)
            return stdout:match("^%d+\n") ~= nil
        end,
    })
    return assert(process.stdout:match("^%d+"))
end

local function is_running(pid)
    return exec("kill -0 " .. pid).status == 0
end

local parent_pid, child_pid

testbox.after_each(function(test_case)
    if test_case.name == "child" then
        expect_equal(is_running(child_pid), true)
        test_case.passed = true
        test_case.path[1] = "changed by hook 1"
        expect_equal("hook error", "expected hook result")
    end
end)

testbox.after_each(function(test_case)
    expect_equal(test_case.passed, false)
    expect_equal(is_running(parent_pid), true)

    if test_case.name == "child" then
        expect_equal(test_case.path, { "parent", "child" })
        expect_equal(is_running(child_pid), true)
    else
        expect_equal(test_case.path, { "parent" })
        expect_equal(is_running(child_pid), false)
    end

    print(test_case.name .. " hook 2")
end)

test("parent", function()
    parent_pid = start_process()
    test("child", function()
        child_pid = start_process()
        expect_equal("body error", "expected body result")
    end)
    print("parent body continued after child failure")
end)

test("skipped by fail-fast", function()
    print("later test ran")
end)
