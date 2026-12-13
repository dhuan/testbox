--[[ EXPECTED OUTPUT
📁 after_each.lua
⌛ run parent
run parent > run nested
  ✅ run nested
run parent
✅ run parent
run last
✅ run last

📁 after_each.lua
⌛ run parent
run parent > run nested
  ✅ run nested
run parent
✅ run parent
run last
✅ run last
END EXPECTED OUTPUT --]]

-- OPTIONS: -p test/fixtures/after_each_prelude.lua -t '^run' test/after_each.lua

test("run parent", function()
    test("skip nested", function()
        error("filtered test ran")
    end)
    test("run nested", function() end)
end)

test("skip parent", function()
    test("run unreachable", function() end)
end)

test("run last", function() end)
