testbox.after_each(function(test_case)
    expect_equal(test_case.name, test_case.path[#test_case.path])
    expect_equal(test_case.passed, true)

    if test_case.name == "run nested" then
        local ok, err = pcall(test, "run reentrant", function() end)
        expect_equal(ok, false)
        expect_equal(tostring(err):find("test() cannot be called from an after_each hook", 1, true) ~= nil, true)
    end

    print(table.concat(test_case.path, " > "))
end)
