"""Guest-only runner. Reserve distinct exit codes for completed test runs."""
import os
import sys
import types
import unittest

sys.path.insert(0, os.getcwd())
module = types.ModuleType("regression")
sys.modules[module.__name__] = module
exec(compile(sys.stdin.buffer.read(), "<regression>", "exec"), vars(module))
suite = unittest.defaultTestLoader.loadTestsFromModule(module)
result = unittest.TextTestRunner(verbosity=2).run(suite)
if (result.testsRun != 1 or result.errors or result.skipped
        or result.expectedFailures or result.unexpectedSuccesses):
    sys.exit(2)
sys.exit(10 if result.wasSuccessful() else 11)
