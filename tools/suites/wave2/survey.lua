local survey = {}
local passed, failed = 0, 0
local scopes = {}

function survey.context(name, body)
  scopes[#scopes + 1] = name
  body()
  scopes[#scopes] = nil
end

function survey.case(name, body)
  scopes[#scopes + 1] = name
  local label = table.concat(scopes, " / ")
  scopes[#scopes] = nil
  local ok, err = pcall(body)
  if ok then
    passed = passed + 1
    print("PASS\t" .. label)
  else
    failed = failed + 1
    print("FAIL\t" .. label .. "\t" .. tostring(err):gsub("\n", "\\n"))
  end
end

function survey.finish()
  print(("RESULT\t%d\t%d"):format(passed, failed))
  assert(failed == 0, "failed cases: " .. failed)
end

function survey.asserter()
  local require_true = assert
  local methods = {}
  function methods.equal(expected, actual)
    require_true(expected == actual,
      ("expected %q, received %q"):format(tostring(expected), tostring(actual)))
  end
  methods.equals = methods.equal
  local function same(expected, actual, seen)
    if expected == actual then return true end
    if type(expected) ~= "table" or type(actual) ~= "table" then return false end
    if seen[expected] then return seen[expected] == actual end
    seen[expected] = actual
    for key, value in pairs(expected) do
      if not same(value, actual[key], seen) then return false end
    end
    for key in pairs(actual) do
      if expected[key] == nil then return false end
    end
    return true
  end
  function methods.same(expected, actual)
    require_true(same(expected, actual, {}), "structural comparison failed")
  end
  function methods.is_nil(value) methods.equal(nil, value) end
  function methods.is_not_nil(value) require_true(value ~= nil, "expected a value") end
  function methods.match(pattern, subject, from, plain)
    require_true(subject:find(pattern, from, plain), subject)
  end
  return setmetatable(methods, { __call = function(_, ...) return require_true(...) end })
end

function survey.hex(bytes)
  return (bytes:gsub(".", function(char) return ("%02x"):format(char:byte()) end))
end

return survey
